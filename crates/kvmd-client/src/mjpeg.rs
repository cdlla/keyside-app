//! Legacy MJPEG over `/streamer/stream` (multipart/x-mixed-replace).

use bytes::Bytes;
use http_body_util::BodyExt;

use crate::Error;
use crate::auth::AuthToken;
use crate::http::https_stream;
use crate::media::FrameSink;
use crate::stream::FrameKind;
use crate::tls::{Endpoint, Fingerprint};

/// The `boundary` parameter of a `multipart/*` content type.
pub fn boundary_from_content_type(ct: &str) -> Option<String> {
    ct.split(';').skip(1).find_map(|param| {
        let (k, v) = param.split_once('=')?;
        k.trim().eq_ignore_ascii_case("boundary").then(|| v.trim().trim_matches('"').to_owned())
    })
}

enum State {
    /// Looking for the next `--boundary`.
    Seek,
    /// Boundary seen; reading part headers.
    Headers,
    /// Reading a body, of known length or up to the next boundary.
    Body(Option<usize>),
}

/// Incremental splitter for a `multipart/x-mixed-replace` stream of JPEGs.
pub struct MultipartSplitter {
    delim: Vec<u8>,
    /// `\r\n--boundary`, which ends a body that has no `Content-Length`.
    body_end: Vec<u8>,
    buf: Vec<u8>,
    state: State,
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

fn content_length(headers: &[u8]) -> Option<usize> {
    String::from_utf8_lossy(headers).lines().find_map(|l| {
        let (k, v) = l.split_once(':')?;
        k.trim().eq_ignore_ascii_case("content-length").then(|| v.trim().parse().ok())?
    })
}

impl MultipartSplitter {
    pub fn new(boundary: &str) -> Self {
        let delim = format!("--{boundary}").into_bytes();
        let body_end = [b"\r\n".as_slice(), &delim].concat();
        MultipartSplitter { delim, body_end, buf: Vec::new(), state: State::Seek }
    }

    /// Feeds bytes; returns the bodies completed by them, in order.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<Bytes> {
        self.buf.extend_from_slice(chunk);
        let mut out = Vec::new();
        loop {
            match self.state {
                State::Seek => match find(&self.buf, &self.delim) {
                    Some(i) => {
                        self.buf.drain(..i + self.delim.len());
                        self.state = State::Headers;
                    }
                    None => {
                        let keep = self.delim.len() - 1;
                        if self.buf.len() > keep {
                            self.buf.drain(..self.buf.len() - keep);
                        }
                        return out;
                    }
                },
                State::Headers => {
                    let Some(i) = find(&self.buf, b"\r\n\r\n") else { return out };
                    let len = content_length(&self.buf[..i]);
                    self.buf.drain(..i + 4);
                    self.state = State::Body(len);
                }
                State::Body(Some(n)) => {
                    if self.buf.len() < n {
                        return out;
                    }
                    out.push(Bytes::copy_from_slice(&self.buf[..n]));
                    self.buf.drain(..n);
                    self.state = State::Seek;
                }
                State::Body(None) => {
                    let Some(i) = find(&self.buf, &self.body_end) else { return out };
                    out.push(Bytes::copy_from_slice(&self.buf[..i]));
                    self.buf.drain(..i);
                    self.state = State::Seek;
                }
            }
        }
    }
}

fn random_key() -> String {
    use std::hash::{BuildHasher, Hasher};
    (0..2)
        .map(|_| format!("{:08x}", std::collections::hash_map::RandomState::new().build_hasher().finish() as u32))
        .collect()
}

/// Streams `GET /streamer/stream` and hands each JPEG to `sink`. Never returns `Ok`: it ends
/// when the connection does (`Unreachable("connection closed")`) or when the future is dropped.
pub async fn run_mjpeg(
    ep: &Endpoint,
    pin: &Fingerprint,
    token: Option<&AuthToken>,
    sink: &mut dyn FrameSink,
) -> Result<(), Error> {
    let cookie = token.map(AuthToken::cookie_header);
    let mut headers = Vec::new();
    if let Some(c) = &cookie {
        headers.push(("Cookie", c.as_str()));
    }
    let path = format!("/streamer/stream?key={}", random_key());
    let (status, resp_headers, mut body) = https_stream(ep, pin, &path, &headers).await?;
    match status {
        200 => {}
        401 | 403 => return Err(Error::AuthRequired),
        _ => return Err(Error::Unreachable("connection failed".into())),
    }
    let boundary = resp_headers
        .get(http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(boundary_from_content_type)
        .ok_or_else(|| Error::Protocol("no multipart boundary".into()))?;
    let mut splitter = MultipartSplitter::new(&boundary);
    while let Some(frame) = body.frame().await {
        let frame = frame.map_err(|e| Error::Unreachable(e.to_string()))?;
        if let Some(data) = frame.data_ref() {
            for jpeg in splitter.push(data) {
                sink.frame(FrameKind::Jpeg, jpeg);
            }
        }
    }
    Err(Error::Unreachable("connection closed".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const B: &str = "boundarydonotcross";

    fn part(body: &[u8], with_len: bool) -> Vec<u8> {
        let mut p = format!("--{B}\r\nContent-Type: image/jpeg\r\n").into_bytes();
        if with_len {
            p.extend_from_slice(format!("Content-Length: {}\r\n", body.len()).as_bytes());
        }
        p.extend_from_slice(b"X-Timestamp: 1.0\r\n\r\n");
        p.extend_from_slice(body);
        p.extend_from_slice(b"\r\n");
        p
    }

    fn jpeg(tag: u8) -> Vec<u8> {
        vec![0xFF, 0xD8, tag, tag, 0xFF, 0xD9]
    }

    #[test]
    fn splits_with_content_length() {
        let mut s = MultipartSplitter::new(B);
        let data = [part(&jpeg(1), true), part(&jpeg(2), true)].concat();
        let out = s.push(&data);
        assert_eq!(out, vec![jpeg(1), jpeg(2)]);
    }

    #[test]
    fn splits_without_content_length() {
        let mut s = MultipartSplitter::new(B);
        let data = [part(&jpeg(1), false), part(&jpeg(2), false), part(&jpeg(3), false)].concat();
        let out = s.push(&data);
        // The last part is only complete once the next boundary arrives.
        assert_eq!(out, vec![jpeg(1), jpeg(2)]);
        assert_eq!(s.push(format!("--{B}\r\n").as_bytes()), vec![jpeg(3)]);
    }

    #[test]
    fn handles_parts_split_across_chunks() {
        for with_len in [true, false] {
            let mut s = MultipartSplitter::new(B);
            let data = [part(&jpeg(1), with_len), part(&jpeg(2), with_len), part(&jpeg(3), with_len)].concat();
            let mut out = Vec::new();
            for b in &data {
                out.extend(s.push(&[*b]));
            }
            out.extend(s.push(format!("--{B}\r\n").as_bytes()));
            assert_eq!(out, vec![jpeg(1), jpeg(2), jpeg(3)], "with_len={with_len}");
        }
    }

    #[test]
    fn content_length_wins_over_boundary_in_data() {
        let mut body = vec![0xFF, 0xD8];
        body.extend_from_slice(format!("\r\n--{B}\r\n").as_bytes());
        body.extend_from_slice(&[0xFF, 0xD9]);
        let mut s = MultipartSplitter::new(B);
        let data = [part(&body, true), part(&jpeg(2), true)].concat();
        assert_eq!(s.push(&data), vec![body, jpeg(2)]);
    }

    #[test]
    fn boundary_parsing() {
        let p = boundary_from_content_type;
        assert_eq!(p("multipart/x-mixed-replace;boundary=boundarydonotcross").as_deref(), Some(B));
        assert_eq!(p("multipart/x-mixed-replace; boundary=boundarydonotcross").as_deref(), Some(B));
        assert_eq!(p("multipart/x-mixed-replace; boundary=\"boundarydonotcross\"").as_deref(), Some(B));
        assert_eq!(p("multipart/x-mixed-replace; Boundary=abc; charset=x").as_deref(), Some("abc"));
        assert_eq!(p("image/jpeg"), None);
    }
}
