//! The audio section of a WebRTC offer, read from its SDP text (pure).

/// The direction the offer's audio m-line declares, from the offerer's (the device's) side.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    SendOnly,
    RecvOnly,
    SendRecv,
    Inactive,
}

impl Direction {
    /// Whether the device takes audio from us (a microphone) on this m-line.
    pub fn device_receives(self) -> bool {
        matches!(self, Direction::RecvOnly | Direction::SendRecv)
    }

    /// Whether the device sends audio (its sound) on this m-line.
    pub fn device_sends(self) -> bool {
        matches!(self, Direction::SendOnly | Direction::SendRecv)
    }
}

/// The offer's Opus audio m-line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OfferAudio {
    /// The m-line's index among all `m=` lines, from 0.
    pub mline: u32,
    /// The Opus payload type.
    pub pt: u8,
    /// The rtpmap's channel count (1 when it has none).
    pub channels: u8,
    pub direction: Direction,
}

/// The first `m=audio` section with an Opus rtpmap, or `None` when the offer has none.
pub fn offer_audio(sdp: &str) -> Option<OfferAudio> {
    let mut mline = 0u32;
    let mut lines = sdp.lines().map(str::trim_end).peekable();
    // Skip the session part, up to the first m-line.
    while lines.next_if(|l| !l.starts_with("m=")).is_some() {}
    while let Some(m) = lines.next() {
        let mut section = Vec::new();
        while let Some(l) = lines.next_if(|l| !l.starts_with("m=")) {
            section.push(l);
        }
        if let Some(found) = audio_section(mline, m, &section) {
            return Some(found);
        }
        mline += 1;
    }
    None
}

/// The section of m-line `mline` (`m` is its `m=` line, `attrs` the lines after it) if it is Opus audio.
fn audio_section(mline: u32, m: &str, attrs: &[&str]) -> Option<OfferAudio> {
    if !m.starts_with("m=audio ") {
        return None;
    }
    let (pt, channels) = attrs.iter().find_map(|l| opus_rtpmap(l))?;
    let direction = attrs
        .iter()
        .find_map(|l| match l.strip_prefix("a=")? {
            "sendonly" => Some(Direction::SendOnly),
            "recvonly" => Some(Direction::RecvOnly),
            "sendrecv" => Some(Direction::SendRecv),
            "inactive" => Some(Direction::Inactive),
            _ => None,
        })
        .unwrap_or(Direction::SendRecv);
    Some(OfferAudio { mline, pt, channels, direction })
}

/// `(pt, channels)` of an `a=rtpmap:<pt> opus/<rate>[/<channels>]` line.
fn opus_rtpmap(line: &str) -> Option<(u8, u8)> {
    let (pt, encoding) = line.strip_prefix("a=rtpmap:")?.split_once(' ')?;
    let mut fields = encoding.trim().split('/');
    if !fields.next()?.eq_ignore_ascii_case("opus") {
        return None;
    }
    let channels = fields.nth(1).map_or(Some(1), |c| c.trim().parse().ok())?;
    Some((pt.trim().parse().ok()?, channels))
}

#[cfg(test)]
mod tests {
    use super::*;

    const VIDEO: &str = "m=video 9 UDP/TLS/RTP/SAVPF 96\r\nc=IN IP4 0.0.0.0\r\na=rtpmap:96 H264/90000\r\n\
                         a=mid:v\r\na=sendonly\r\n";

    fn audio(direction: Option<&str>) -> String {
        let mut s = "m=audio 1 RTP/SAVPF 111\r\nc=IN IP4 0.0.0.0\r\na=rtpmap:111 OPUS/48000/2\r\n\
                     a=fmtp:111 sprop-stereo=1\r\na=mid:a\r\n"
            .to_owned();
        if let Some(d) = direction {
            s.push_str(&format!("a={d}\r\n"));
        }
        s
    }

    fn offer(sections: &[&str]) -> String {
        format!("v=0\r\no=- 1 1 IN IP4 0.0.0.0\r\ns=-\r\nt=0 0\r\na=group:BUNDLE v a\r\n{}", sections.concat())
    }

    #[test]
    fn ustreamer_offer_audio_is_found_after_video() {
        let sdp = offer(&[VIDEO, &audio(Some("sendrecv"))]);
        assert_eq!(
            offer_audio(&sdp),
            Some(OfferAudio { mline: 1, pt: 111, channels: 2, direction: Direction::SendRecv })
        );
    }

    #[test]
    fn audio_first_offer_gives_mline_zero() {
        let sdp = offer(&[&audio(Some("sendrecv")), VIDEO]);
        assert_eq!(offer_audio(&sdp).map(|a| a.mline), Some(0));
    }

    #[test]
    fn direction_table_follows_the_attribute() {
        let table = [
            ("sendonly", Direction::SendOnly, false, true),
            ("recvonly", Direction::RecvOnly, true, false),
            ("sendrecv", Direction::SendRecv, true, true),
            ("inactive", Direction::Inactive, false, false),
        ];
        for (attr, direction, receives, sends) in table {
            let got = offer_audio(&offer(&[VIDEO, &audio(Some(attr))])).expect(attr);
            assert_eq!(got.direction, direction, "{attr}");
            assert_eq!(direction.device_receives(), receives, "{attr}");
            assert_eq!(direction.device_sends(), sends, "{attr}");
        }
    }

    #[test]
    fn missing_direction_means_sendrecv() {
        // The video section's `a=sendonly` belongs to the video m-line, not to the audio one.
        let got = offer_audio(&offer(&[VIDEO, &audio(None)])).unwrap();
        assert_eq!(got.direction, Direction::SendRecv);
    }

    #[test]
    fn video_only_offer_has_no_audio() {
        assert_eq!(offer_audio(&offer(&[VIDEO])), None);
    }

    #[test]
    fn payload_type_is_read_not_assumed() {
        let section = "m=audio 9 UDP/TLS/RTP/SAVPF 109\r\nc=IN IP4 0.0.0.0\r\na=rtpmap:109 opus/48000/2\r\n\
                       a=mid:a\r\na=recvonly\r\n";
        let got = offer_audio(&offer(&[VIDEO, section])).unwrap();
        assert_eq!(got, OfferAudio { mline: 1, pt: 109, channels: 2, direction: Direction::RecvOnly });
    }

    #[test]
    fn mono_rtpmap_defaults_to_one_channel_and_non_opus_audio_is_skipped() {
        let pcmu = "m=audio 9 RTP/AVP 0\r\na=rtpmap:0 PCMU/8000\r\n";
        let opus = "m=audio 9 RTP/AVP 100\r\na=rtpmap:100 opus/48000\r\n";
        let got = offer_audio(&offer(&[VIDEO, pcmu, opus])).unwrap();
        assert_eq!(got, OfferAudio { mline: 2, pt: 100, channels: 1, direction: Direction::SendRecv });
    }
}
