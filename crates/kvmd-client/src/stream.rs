//! Stream modes, the Auto/fallback policy and frame kinds.

use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// The user's stream choice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StreamMode {
    #[default]
    Auto,
    Direct,
    #[serde(rename = "webrtc")]
    WebRtc,
    Mjpeg,
}

impl StreamMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Direct => "direct",
            Self::WebRtc => "webrtc",
            Self::Mjpeg => "mjpeg",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Direct => StreamKind::Direct.label(),
            Self::WebRtc => StreamKind::WebRtc.label(),
            Self::Mjpeg => StreamKind::Mjpeg.label(),
        }
    }

    fn kind(self) -> Option<StreamKind> {
        match self {
            Self::Auto => None,
            Self::Direct => Some(StreamKind::Direct),
            Self::WebRtc => Some(StreamKind::WebRtc),
            Self::Mjpeg => Some(StreamKind::Mjpeg),
        }
    }
}

impl FromStr for StreamMode {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, String> {
        match s {
            "auto" => Ok(Self::Auto),
            "direct" => Ok(Self::Direct),
            "webrtc" => Ok(Self::WebRtc),
            "mjpeg" => Ok(Self::Mjpeg),
            other => Err(format!("unknown stream mode {other:?}")),
        }
    }
}

/// A concrete stream transport.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamKind {
    Direct,
    WebRtc,
    Mjpeg,
}

impl StreamKind {
    /// Order Auto tries the kinds in.
    pub const AUTO_ORDER: [StreamKind; 3] = [StreamKind::Direct, StreamKind::WebRtc, StreamKind::Mjpeg];

    pub fn label(self) -> &'static str {
        match self {
            Self::Direct => "Direct H.264",
            Self::WebRtc => "WebRTC H.264",
            Self::Mjpeg => "Legacy MJPEG",
        }
    }
}

/// What the viewer's GStreamer can play.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalSupport {
    pub webrtc: bool,
    pub mjpeg: bool,
}

/// What to do after a failed attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PolicyStep {
    /// Start `kind` immediately.
    Switch(StreamKind),
    /// Wait the back-off, then run `kind`; `offer_auto` asks the UI to show the fixed-choice banner.
    Retry { kind: StreamKind, offer_auto: bool },
}

/// Chooses which stream to run and how to fall back.
#[derive(Debug)]
pub struct StreamPolicy {
    mode: StreamMode,
    local: LocalSupport,
    device_h264: Option<bool>,
    sticky: Option<StreamKind>,
    current: Option<StreamKind>,
    failures: u32,
}

impl StreamPolicy {
    pub fn new(mode: StreamMode, local: LocalSupport) -> Self {
        Self { mode, local, device_h264: None, sticky: None, current: None, failures: 0 }
    }

    pub fn mode(&self) -> StreamMode {
        self.mode
    }

    /// Changes the mode, resetting counters and stickiness.
    pub fn set_mode(&mut self, mode: StreamMode) {
        self.mode = mode;
        self.sticky = None;
        self.current = None;
        self.failures = 0;
    }

    /// A new connection starts: failures of the previous one don't count against it. Auto keeps its sticky kind.
    pub fn reset_failures(&mut self) {
        self.failures = 0;
    }

    pub fn set_device_h264(&mut self, h264: Option<bool>) {
        self.device_h264 = h264;
    }

    fn available(&self, kind: StreamKind) -> bool {
        match kind {
            StreamKind::Direct => true,
            StreamKind::WebRtc => self.local.webrtc && self.device_h264 != Some(false),
            StreamKind::Mjpeg => self.local.mjpeg,
        }
    }

    fn available_kinds(&self) -> Vec<StreamKind> {
        StreamKind::AUTO_ORDER.into_iter().filter(|k| self.available(*k)).collect()
    }

    /// The kind to run now, or why the chosen mode cannot run.
    pub fn start_kind(&mut self) -> Result<StreamKind, &'static str> {
        let kind = match self.mode.kind() {
            None => self.sticky.unwrap_or_else(|| self.available_kinds()[0]),
            Some(kind) if self.available(kind) => kind,
            Some(StreamKind::WebRtc) if self.local.webrtc => return Err("not offered by this PiKVM"),
            Some(StreamKind::WebRtc) => return Err("needs GStreamer WebRTC plugins (libnice)"),
            Some(_) => return Err("needs GStreamer JPEG plugins"),
        };
        self.current = Some(kind);
        Ok(kind)
    }

    /// The current stream delivered video.
    pub fn on_live(&mut self) {
        self.failures = 0;
        if self.mode == StreamMode::Auto {
            self.sticky = self.current;
        }
    }

    /// The current attempt failed.
    pub fn on_failed(&mut self) -> PolicyStep {
        self.failures += 1;
        let current = self.current.unwrap_or(StreamKind::Direct);
        if let Some(kind) = self.mode.kind() {
            return PolicyStep::Retry { kind, offer_auto: self.failures >= 2 };
        }
        let kinds = self.available_kinds();
        if (self.failures as usize) < kinds.len() {
            let pos = kinds.iter().position(|k| *k == current).map_or(0, |p| p + 1);
            let next = kinds[pos % kinds.len()];
            self.current = Some(next);
            PolicyStep::Switch(next)
        } else {
            self.failures = 0;
            self.sticky = None;
            self.current = Some(kinds[0]);
            PolicyStep::Retry { kind: kinds[0], offer_auto: false }
        }
    }
}

/// A video frame as delivered to a sink.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameKind {
    H264 { key: bool },
    Jpeg,
}

#[cfg(test)]
mod tests {
    use super::*;
    use StreamKind::*;

    const ALL: LocalSupport = LocalSupport { webrtc: true, mjpeg: true };

    #[test]
    fn mode_strings_round_trip() {
        for (m, s) in [
            (StreamMode::Auto, "auto"),
            (StreamMode::Direct, "direct"),
            (StreamMode::WebRtc, "webrtc"),
            (StreamMode::Mjpeg, "mjpeg"),
        ] {
            assert_eq!(m.as_str(), s);
            assert_eq!(s.parse::<StreamMode>().unwrap(), m);
            assert_eq!(serde_json::to_string(&m).unwrap(), format!("\"{s}\""));
            assert_eq!(serde_json::from_str::<StreamMode>(&format!("\"{s}\"")).unwrap(), m);
        }
        assert!("bogus".parse::<StreamMode>().is_err());
        assert_eq!(StreamMode::default(), StreamMode::Auto);
    }

    #[test]
    fn labels_verbatim() {
        assert_eq!(StreamMode::Auto.label(), "Auto");
        assert_eq!(StreamMode::Direct.label(), "Direct H.264");
        assert_eq!(StreamMode::WebRtc.label(), "WebRTC H.264");
        assert_eq!(StreamMode::Mjpeg.label(), "Legacy MJPEG");
        assert_eq!(StreamKind::AUTO_ORDER, [Direct, WebRtc, Mjpeg]);
    }

    #[test]
    fn auto_walks_order_then_retries_from_top() {
        let mut p = StreamPolicy::new(StreamMode::Auto, ALL);
        assert_eq!(p.start_kind(), Ok(Direct));
        assert_eq!(p.on_failed(), PolicyStep::Switch(WebRtc));
        assert_eq!(p.on_failed(), PolicyStep::Switch(Mjpeg));
        assert_eq!(p.on_failed(), PolicyStep::Retry { kind: Direct, offer_auto: false });
        assert_eq!(p.start_kind(), Ok(Direct));
    }

    #[test]
    fn auto_skips_webrtc_without_device_h264() {
        let mut p = StreamPolicy::new(StreamMode::Auto, ALL);
        p.set_device_h264(Some(false));
        assert_eq!(p.start_kind(), Ok(Direct));
        assert_eq!(p.on_failed(), PolicyStep::Switch(Mjpeg));
        assert_eq!(p.on_failed(), PolicyStep::Retry { kind: Direct, offer_auto: false });
    }

    #[test]
    fn auto_skips_unsupported_locally() {
        let mut p = StreamPolicy::new(StreamMode::Auto, LocalSupport { webrtc: false, mjpeg: false });
        assert_eq!(p.start_kind(), Ok(Direct));
        assert_eq!(p.on_failed(), PolicyStep::Retry { kind: Direct, offer_auto: false });
        let mut p = StreamPolicy::new(StreamMode::Auto, LocalSupport { webrtc: false, mjpeg: true });
        assert_eq!(p.start_kind(), Ok(Direct));
        assert_eq!(p.on_failed(), PolicyStep::Switch(Mjpeg));
    }

    #[test]
    fn auto_sticks_after_live() {
        let mut p = StreamPolicy::new(StreamMode::Auto, ALL);
        assert_eq!(p.start_kind(), Ok(Direct));
        assert_eq!(p.on_failed(), PolicyStep::Switch(WebRtc));
        p.on_live();
        assert_eq!(p.start_kind(), Ok(WebRtc));
        assert_eq!(p.on_failed(), PolicyStep::Switch(Mjpeg));
    }

    #[test]
    fn fixed_banner_after_two() {
        let mut p = StreamPolicy::new(StreamMode::Direct, ALL);
        assert_eq!(p.start_kind(), Ok(Direct));
        assert_eq!(p.on_failed(), PolicyStep::Retry { kind: Direct, offer_auto: false });
        assert_eq!(p.on_failed(), PolicyStep::Retry { kind: Direct, offer_auto: true });
        p.on_live();
        assert_eq!(p.on_failed(), PolicyStep::Retry { kind: Direct, offer_auto: false });
    }

    #[test]
    fn reset_failures_keeps_sticky() {
        let mut p = StreamPolicy::new(StreamMode::Direct, ALL);
        assert_eq!(p.start_kind(), Ok(Direct));
        assert_eq!(p.on_failed(), PolicyStep::Retry { kind: Direct, offer_auto: false });
        p.reset_failures();
        assert_eq!(p.on_failed(), PolicyStep::Retry { kind: Direct, offer_auto: false });

        let mut p = StreamPolicy::new(StreamMode::Auto, ALL);
        assert_eq!(p.start_kind(), Ok(Direct));
        assert_eq!(p.on_failed(), PolicyStep::Switch(WebRtc));
        p.on_live();
        assert_eq!(p.on_failed(), PolicyStep::Switch(Mjpeg));
        p.reset_failures();
        assert_eq!(p.start_kind(), Ok(WebRtc));
        assert_eq!(p.on_failed(), PolicyStep::Switch(Mjpeg));
    }

    #[test]
    fn fixed_webrtc_unsupported_is_err() {
        let mut p = StreamPolicy::new(StreamMode::WebRtc, LocalSupport { webrtc: false, mjpeg: true });
        assert_eq!(p.start_kind(), Err("needs GStreamer WebRTC plugins (libnice)"));
        let mut p = StreamPolicy::new(StreamMode::WebRtc, ALL);
        p.set_device_h264(Some(false));
        assert_eq!(p.start_kind(), Err("not offered by this PiKVM"));
        let mut p = StreamPolicy::new(StreamMode::Mjpeg, LocalSupport { webrtc: true, mjpeg: false });
        assert_eq!(p.start_kind(), Err("needs GStreamer JPEG plugins"));
    }

    #[test]
    fn set_mode_resets() {
        let mut p = StreamPolicy::new(StreamMode::Auto, ALL);
        p.start_kind().unwrap();
        p.on_failed();
        p.on_live();
        p.set_mode(StreamMode::Auto);
        assert_eq!(p.start_kind(), Ok(Direct));
        assert_eq!(p.on_failed(), PolicyStep::Switch(WebRtc));
        p.set_mode(StreamMode::Mjpeg);
        assert_eq!(p.mode(), StreamMode::Mjpeg);
        assert_eq!(p.on_failed(), PolicyStep::Retry { kind: Mjpeg, offer_auto: false });
    }
}
