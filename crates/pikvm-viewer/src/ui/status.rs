//! Overlay copy for each session status (spec section 6).

use kvmd_client::session::SessionStatus;
use kvmd_client::stream::{StreamKind, StreamMode};

/// The text of the centred status card, or `None` when no overlay is shown.
pub fn status_text(status: &SessionStatus, profile_name: &str) -> Option<String> {
    use SessionStatus::*;
    Some(match status {
        Connecting => format!("Connecting to {profile_name}…"),
        Live => return None,
        NoSignal => "No video signal from the target computer".to_owned(),
        Reconnecting { attempt, delay } => {
            let secs = (delay.as_millis().div_ceil(1000) as u64).max(1);
            format!("Connection lost. Reconnecting in {secs} s (attempt {attempt})…")
        }
        CertificateChanged { expected, got } => format!(
            "The PiKVM's certificate has changed.\nPinned: {}\nPresented: {}\nNot connecting. If you replaced the certificate on purpose, use System → Trust new certificate…",
            expected.to_colon_hex(),
            got.to_colon_hex()
        ),
        LoginRefused => "Login refused".to_owned(),
        Failed(text) => text.clone(),
        Closed => "Disconnected".to_owned(),
    })
}

/// The window subtitle: the active stream's label (`Auto: <label>` in Auto), empty when nothing is live.
pub fn subtitle_text(mode: StreamMode, active: Option<StreamKind>) -> String {
    match (mode, active) {
        (_, None) => String::new(),
        (StreamMode::Auto, Some(kind)) => format!("Auto: {}", kind.label()),
        (_, Some(kind)) => kind.label().to_owned(),
    }
}

/// The banner for a fixed stream choice that doesn't work.
pub fn banner_text(kind: StreamKind, reason: &str) -> String {
    format!("{} isn't working: {reason}", kind.label())
}

/// The colour of the command bar's stream dot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DotState {
    Live,
    Starting,
    Failed,
}

/// What the stream parts of the window show: the chosen mode, the active stream, liveness, the failure banner
/// and, once Auto has tried everything, the last failure on the status card.
#[derive(Debug, Clone, PartialEq)]
pub struct StreamUiState {
    pub mode: StreamMode,
    active: Option<StreamKind>,
    live: bool,
    banner: Option<String>,
    /// Kinds that failed since the stream was last active.
    failed: Vec<StreamKind>,
    last_failure: Option<(StreamKind, String)>,
    /// Auto started a kind that had already failed: every kind failed at least once.
    wrapped: bool,
}

impl StreamUiState {
    pub fn new(mode: StreamMode) -> Self {
        Self { mode, active: None, live: false, banner: None, failed: Vec::new(), last_failure: None, wrapped: false }
    }

    /// A session is (re)started: nothing of the previous one applies.
    pub fn on_connect(&mut self) {
        *self = Self::new(self.mode);
    }

    pub fn on_starting(&mut self, kind: StreamKind) {
        self.active = None;
        self.wrapped |= self.mode == StreamMode::Auto && self.failed.contains(&kind);
    }

    /// The session's status. While it (re)connects, the fixed-choice banner is hidden: a lost connection says
    /// nothing about the stream choice.
    pub fn on_status(&mut self, status: &SessionStatus) {
        self.live = *status == SessionStatus::Live;
        if matches!(status, SessionStatus::Connecting | SessionStatus::Reconnecting { .. }) {
            self.banner = None;
        }
    }

    pub fn on_active(&mut self, kind: StreamKind) {
        self.active = Some(kind);
        self.banner = None;
        self.failed.clear();
        self.last_failure = None;
        self.wrapped = false;
    }

    pub fn on_failed(&mut self, kind: StreamKind, reason: &str, offer_auto: bool) {
        if offer_auto {
            self.banner = Some(banner_text(kind, reason));
        }
        self.failed.push(kind);
        self.last_failure = Some((kind, reason.to_owned()));
    }

    pub fn on_choose(&mut self, mode: StreamMode) {
        *self = Self { live: self.live, ..Self::new(mode) };
    }

    pub fn subtitle(&self) -> String {
        subtitle_text(self.mode, self.active.filter(|_| self.live))
    }

    /// Failed after a failure with nothing active since; Live while a kind plays on a live session; else Starting.
    pub fn dot_state(&self) -> DotState {
        // `failed` is cleared whenever a kind becomes active, so a failure here is newer than `active`.
        if !self.failed.is_empty() {
            DotState::Failed
        } else if self.live && self.active.is_some() {
            DotState::Live
        } else {
            DotState::Starting
        }
    }

    pub fn banner(&self) -> Option<&str> {
        self.banner.as_deref()
    }

    /// The status card for `status`: `status_text`, plus the last failure while Auto keeps failing.
    pub fn status_text(&self, status: &SessionStatus, profile_name: &str) -> Option<String> {
        match (status, &self.last_failure) {
            (SessionStatus::Connecting, Some((kind, reason))) if self.wrapped => {
                Some(format!("Connecting to {profile_name}… (last: {}: {reason})", kind.label()))
            }
            _ => status_text(status, profile_name),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use kvmd_client::stream::{StreamKind, StreamMode};
    use kvmd_client::tls::Fingerprint;

    use super::*;

    #[test]
    fn subtitle_text_copy() {
        assert_eq!(subtitle_text(StreamMode::Auto, Some(StreamKind::Mjpeg)), "Auto: Legacy MJPEG");
        assert_eq!(subtitle_text(StreamMode::Direct, Some(StreamKind::Direct)), "Direct H.264");
        assert_eq!(subtitle_text(StreamMode::WebRtc, Some(StreamKind::WebRtc)), "WebRTC H.264");
        assert_eq!(subtitle_text(StreamMode::Auto, None), "");
        assert_eq!(subtitle_text(StreamMode::Direct, None), "");
    }

    #[test]
    fn new_connect_clears_banner_and_subtitle() {
        let mut s = StreamUiState::new(StreamMode::Direct);
        s.on_status(&SessionStatus::Live);
        s.on_active(StreamKind::Direct);
        assert_eq!(s.subtitle(), "Direct H.264");
        s.on_failed(StreamKind::Direct, "no video received", true);
        assert_eq!(s.banner(), Some("Direct H.264 isn't working: no video received"));
        s.on_connect();
        assert_eq!(s.banner(), None);
        assert_eq!(s.subtitle(), "");
        s.on_active(StreamKind::Direct);
        assert_eq!(s.subtitle(), "", "not live yet");
    }

    #[test]
    fn choose_clears_old_kind_and_banner() {
        let mut s = StreamUiState::new(StreamMode::Direct);
        s.on_status(&SessionStatus::Live);
        s.on_active(StreamKind::Direct);
        s.on_failed(StreamKind::Direct, "x", true);
        s.on_choose(StreamMode::Auto);
        assert_eq!((s.subtitle().as_str(), s.banner()), ("", None));
        s.on_failed(StreamKind::Mjpeg, "x", false);
        assert_eq!(s.banner(), None);
    }

    #[test]
    fn reconnecting_hides_banner() {
        for status in
            [SessionStatus::Reconnecting { attempt: 1, delay: Duration::from_secs(1) }, SessionStatus::Connecting]
        {
            let mut s = StreamUiState::new(StreamMode::Direct);
            s.on_status(&SessionStatus::Connecting);
            s.on_failed(StreamKind::Direct, "connection failed", true);
            assert_eq!(s.banner(), Some("Direct H.264 isn't working: connection failed"));
            s.on_status(&status);
            assert_eq!(s.banner(), None, "{status:?}");
        }
    }

    #[test]
    fn auto_wrap_shows_last_failure() {
        let connecting = SessionStatus::Connecting;
        let mut s = StreamUiState::new(StreamMode::Auto);
        s.on_status(&connecting);
        s.on_starting(StreamKind::Direct);
        s.on_failed(StreamKind::Direct, "not offered by this PiKVM", false);
        s.on_starting(StreamKind::WebRtc);
        s.on_failed(StreamKind::WebRtc, "WebRTC couldn't connect (network)", false);
        s.on_starting(StreamKind::Mjpeg);
        s.on_failed(StreamKind::Mjpeg, "no video received", false);
        // Still walking the order: plain text.
        assert_eq!(s.status_text(&connecting, "work").as_deref(), Some("Connecting to work…"));
        s.on_starting(StreamKind::Direct);
        assert_eq!(
            s.status_text(&connecting, "work").as_deref(),
            Some("Connecting to work… (last: Legacy MJPEG: no video received)")
        );
        assert_eq!(s.status_text(&SessionStatus::NoSignal, "work"), status_text(&SessionStatus::NoSignal, "work"));
        s.on_active(StreamKind::Direct);
        assert_eq!(s.status_text(&connecting, "work").as_deref(), Some("Connecting to work…"));
    }

    #[test]
    fn fixed_retry_keeps_plain_status() {
        let mut s = StreamUiState::new(StreamMode::Direct);
        s.on_starting(StreamKind::Direct);
        s.on_failed(StreamKind::Direct, "no video received", false);
        s.on_starting(StreamKind::Direct);
        assert_eq!(s.status_text(&SessionStatus::Connecting, "work").as_deref(), Some("Connecting to work…"));
    }

    #[test]
    fn dot_live_when_active() {
        let mut s = StreamUiState::new(StreamMode::Auto);
        s.on_status(&SessionStatus::Live);
        s.on_starting(StreamKind::Direct);
        assert_eq!(s.dot_state(), DotState::Starting);
        s.on_active(StreamKind::Direct);
        assert_eq!(s.dot_state(), DotState::Live);
    }

    #[test]
    fn dot_failed_after_failure() {
        let mut s = StreamUiState::new(StreamMode::Direct);
        s.on_status(&SessionStatus::Live);
        s.on_active(StreamKind::Direct);
        s.on_starting(StreamKind::Direct);
        s.on_failed(StreamKind::Direct, "no video received", true);
        assert_eq!(s.dot_state(), DotState::Failed);
        // Retrying the same kind doesn't clear the failure until something is live again.
        s.on_starting(StreamKind::Direct);
        assert_eq!(s.dot_state(), DotState::Failed);
        s.on_active(StreamKind::Direct);
        assert_eq!(s.dot_state(), DotState::Live);
    }

    #[test]
    fn dot_starting_after_connect() {
        let mut s = StreamUiState::new(StreamMode::Direct);
        s.on_status(&SessionStatus::Live);
        s.on_failed(StreamKind::Direct, "x", true);
        s.on_connect();
        assert_eq!(s.dot_state(), DotState::Starting);
        s.on_status(&SessionStatus::Connecting);
        s.on_active(StreamKind::Direct);
        assert_eq!(s.dot_state(), DotState::Starting, "not live yet");
    }

    #[test]
    fn banner_text_copy() {
        assert_eq!(
            banner_text(StreamKind::WebRtc, "no video received"),
            "WebRTC H.264 isn't working: no video received"
        );
    }

    #[test]
    fn overlay_copy() {
        use SessionStatus::*;
        assert_eq!(status_text(&Connecting, "work").as_deref(), Some("Connecting to work…"));
        assert_eq!(status_text(&Live, "work"), None);
        assert_eq!(status_text(&NoSignal, "work").as_deref(), Some("No video signal from the target computer"));
        assert_eq!(
            status_text(&Reconnecting { attempt: 3, delay: Duration::from_millis(3500) }, "work").as_deref(),
            Some("Connection lost. Reconnecting in 4 s (attempt 3)…")
        );
        assert_eq!(
            status_text(&Reconnecting { attempt: 1, delay: Duration::from_millis(20) }, "work").as_deref(),
            Some("Connection lost. Reconnecting in 1 s (attempt 1)…")
        );
        let (a, b) = (Fingerprint([0xAA; 32]), Fingerprint([0xBB; 32]));
        assert_eq!(
            status_text(&CertificateChanged { expected: a, got: b }, "work").unwrap(),
            format!(
                "The PiKVM's certificate has changed.\nPinned: {}\nPresented: {}\nNot connecting. If you replaced the certificate on purpose, use System → Trust new certificate…",
                a.to_colon_hex(),
                b.to_colon_hex()
            )
        );
        assert_eq!(status_text(&LoginRefused, "work").as_deref(), Some("Login refused"));
        assert_eq!(status_text(&Failed("boom".into()), "work").as_deref(), Some("boom"));
        assert_eq!(status_text(&Closed, "work").as_deref(), Some("Disconnected"));
    }
}
