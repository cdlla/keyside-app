//! Whether the command bar is in use, and when playback must end.

use kvmd_client::session::SessionStatus;

/// Whether the command bar is in use: the pointer is over it, or one of its popovers or dialogs is open. While it
/// is, pointer input is not forwarded, and while a popover is open keys go to the popover.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct BarUse {
    pub pointer_on_bar: bool,
    pub menu_open: bool,
}

impl BarUse {
    pub fn in_use(self) -> bool {
        self.pointer_on_bar || self.menu_open
    }

    /// Whether going from `prev` to `next` starts a use of the bar that needs held input released: the pointer
    /// arrives on it, or one of its popovers opens (keys still reach the remote with the pointer on the bar, so a
    /// popover opening then must release them too). A flag falling releases nothing.
    pub fn entering_use(prev: BarUse, next: BarUse) -> bool {
        (!prev.pointer_on_bar && next.pointer_on_bar) || (!prev.menu_open && next.menu_open)
    }
}

/// Whether a session in `status` can no longer deliver a playing macro, so playback stops (and releases what it
/// pressed) instead of carrying on into a reconnect.
pub(crate) fn status_ends_playback(status: &SessionStatus) -> bool {
    matches!(
        status,
        SessionStatus::Reconnecting { .. }
            | SessionStatus::CertificateChanged { .. }
            | SessionStatus::LoginRefused
            | SessionStatus::Failed(_)
            | SessionStatus::Closed
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const ON_BAR: BarUse = BarUse { pointer_on_bar: true, menu_open: false };

    const MENU: BarUse = BarUse { pointer_on_bar: false, menu_open: true };

    const BOTH: BarUse = BarUse { pointer_on_bar: true, menu_open: true };

    #[test]
    fn bar_use_entering_releases() {
        assert!(BarUse::entering_use(BarUse::default(), ON_BAR));
        assert!(BarUse::entering_use(ON_BAR, BOTH));
        assert!(!BarUse::entering_use(BOTH, MENU));
        assert!(!BarUse::entering_use(BarUse::default(), BarUse::default()));
        assert!(BarUse::entering_use(MENU, BOTH));
        assert!(BarUse::entering_use(BarUse::default(), MENU));
    }

    #[test]
    fn losing_the_session_ends_playback() {
        use std::time::Duration;
        assert!(status_ends_playback(&SessionStatus::Reconnecting { attempt: 1, delay: Duration::from_secs(1) }));
        assert!(status_ends_playback(&SessionStatus::Closed));
        assert!(status_ends_playback(&SessionStatus::Failed("x".into())));
        assert!(status_ends_playback(&SessionStatus::LoginRefused));
        assert!(!status_ends_playback(&SessionStatus::Live));
        assert!(!status_ends_playback(&SessionStatus::NoSignal));
        assert!(!status_ends_playback(&SessionStatus::Connecting));
    }

    #[test]
    fn bar_use_in_use() {
        assert!(!BarUse::default().in_use());
        assert!(ON_BAR.in_use());
        assert!(MENU.in_use());
        assert!(BOTH.in_use());
    }
}
