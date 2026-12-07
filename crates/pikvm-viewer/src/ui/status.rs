//! Overlay copy for each session status (spec section 6).

use kvmd_client::session::SessionStatus;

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
            "The PiKVM's certificate has changed.\nPinned: {}\nPresented: {}\nNot connecting. If you replaced the certificate on purpose, use Menu → Trust new certificate…",
            expected.to_colon_hex(),
            got.to_colon_hex()
        ),
        LoginRefused => "Login refused".to_owned(),
        Failed(text) => text.clone(),
        Closed => "Disconnected".to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use kvmd_client::tls::Fingerprint;

    use super::*;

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
                "The PiKVM's certificate has changed.\nPinned: {}\nPresented: {}\nNot connecting. If you replaced the certificate on purpose, use Menu → Trust new certificate…",
                a.to_colon_hex(),
                b.to_colon_hex()
            )
        );
        assert_eq!(status_text(&LoginRefused, "work").as_deref(), Some("Login refused"));
        assert_eq!(status_text(&Failed("boom".into()), "work").as_deref(), Some("boom"));
        assert_eq!(status_text(&Closed, "work").as_deref(), Some("Disconnected"));
    }
}
