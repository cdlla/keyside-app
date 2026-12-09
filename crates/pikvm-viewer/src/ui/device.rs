//! What the PiKVM offers right now, and which of the bar's device menus that shows (spec section 5.1). Pure: no
//! GTK, so the rules are tested here and the bar only applies them.

use kvmd_client::proto::device::{AtxState, GpioState, MsdState, StreamerSettings};
use kvmd_client::proto::kvmd::HidState;

/// The reason a device menu is disabled while `/api/ws` is down.
pub const NOT_CONNECTED: &str = "Not connected";
/// The reason the Drive menu is disabled while kvmd can't see its storage.
pub const STORAGE_NOT_FOUND: &str = "Storage not found";

/// The device state the viewer has seen. Kept across a reconnect (only `online` drops), so the bar doesn't reflow;
/// the new connection's full events replace it.
#[derive(Default, Clone, Debug)]
pub struct DeviceSnapshot {
    /// Whether `/api/ws` is up.
    pub online: bool,
    pub atx: Option<AtxState>,
    pub msd: Option<MsdState>,
    pub gpio: Option<GpioState>,
    pub streamer: Option<StreamerSettings>,
    pub hid: Option<HidState>,
}

/// How a device menu shows in the bar.
#[derive(Clone, Debug, PartialEq)]
pub enum ItemState {
    Hidden,
    /// Shown greyed out, with the reason as its tooltip.
    Disabled(&'static str),
    Enabled,
}

/// The bar's Power, Drive and GPIO menus, and whether System → Device settings… is enabled.
#[derive(Clone, Debug, PartialEq)]
pub struct DeviceView {
    pub power: ItemState,
    pub drive: ItemState,
    pub gpio: ItemState,
    pub settings: bool,
}

/// Applies spec section 5.1 to `d`.
pub fn device_view(d: &DeviceSnapshot) -> DeviceView {
    let online = |present: bool| match (present, d.online) {
        (false, _) => ItemState::Hidden,
        (true, false) => ItemState::Disabled(NOT_CONNECTED),
        (true, true) => ItemState::Enabled,
    };
    let drive = match &d.msd {
        Some(msd) if msd.enabled && d.online && !msd.online => ItemState::Disabled(STORAGE_NOT_FOUND),
        msd => online(msd.as_ref().is_some_and(|m| m.enabled)),
    };
    DeviceView {
        power: online(d.atx.as_ref().is_some_and(|a| a.enabled)),
        drive,
        gpio: online(d.gpio.as_ref().is_some_and(gpio_has_rows)),
        settings: d.online && (d.streamer.is_some() || d.hid.is_some()),
    }
}

/// Whether the GPIO view has something to show: a table row that is not a separator (`None`) and not empty.
pub fn gpio_has_rows(g: &GpioState) -> bool {
    g.model.table.iter().any(|row| row.as_ref().is_some_and(|items| !items.is_empty()))
}

/// Which Power menu actions can run now.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AtxActions {
    pub on: bool,
    pub off: bool,
    pub force_off: bool,
    pub reset: bool,
}

/// Spec section 5.4: none while offline, while ATX is busy or while a call from this app is in flight (no double
/// fire); otherwise "Power on" only with the power LED off, "Power off…" only with it on, the others always.
pub fn atx_actions(a: &AtxState, online: bool, in_flight: bool) -> AtxActions {
    if !online || a.busy || in_flight {
        return AtxActions::default();
    }
    AtxActions { on: !a.power_led, off: a.power_led, force_off: true, reset: true }
}

/// The CSS classes of the power LED (yellow while ATX is busy, else green on, grey off) and the HDD LED (red on,
/// grey off).
pub fn led_classes(a: &AtxState) -> (&'static str, &'static str) {
    let power = match (a.busy, a.power_led) {
        (true, _) => "led-yellow",
        (false, true) => "led-green",
        (false, false) => "led-grey",
    };
    (power, if a.hdd_led { "led-red" } else { "led-grey" })
}

/// The bar's notice for a failed device action: "Couldn't <what>: <error>".
pub fn device_error(what: &str, e: &kvmd_client::Error) -> String {
    format!("Couldn't {what}: {e}")
}

/// The file name suggested for a screenshot: `<profile>-YYYY-MM-DD-HHMMSS.jpg`. Characters of the profile name
/// outside `[A-Za-z0-9._-]` become `_`; an empty name becomes `pikvm`.
pub fn screenshot_name(profile: &str, (y, mo, d, h, mi, s): (i32, u32, u32, u32, u32, u32)) -> String {
    let mut name: String = profile
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') { c } else { '_' })
        .collect();
    if name.is_empty() {
        name = "pikvm".into();
    }
    format!("{name}-{y:04}-{mo:02}-{d:02}-{h:02}{mi:02}{s:02}.jpg")
}

/// The folder the screenshot dialog opens in: `~/Pictures` on macOS, the XDG Pictures folder (else home) elsewhere.
pub fn screenshot_folder(
    macos: bool,
    pictures: Option<std::path::PathBuf>,
    home: std::path::PathBuf,
) -> std::path::PathBuf {
    if macos { home.join("Pictures") } else { pictures.unwrap_or(home) }
}

/// The bar's notice once a screenshot save has finished.
pub fn screenshot_notice(result: &Result<u64, kvmd_client::Error>) -> String {
    match result {
        Ok(_) => "Screenshot saved".into(),
        Err(kvmd_client::Error::Unavailable) => "Couldn't save the screenshot: no video signal".into(),
        Err(e) => format!("Couldn't save the screenshot: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use kvmd_client::Error;
    use kvmd_client::proto::device::GpioItem;

    use super::*;

    fn atx(enabled: bool) -> Option<AtxState> {
        Some(AtxState { enabled, ..AtxState::default() })
    }

    fn msd(enabled: bool, online: bool) -> Option<MsdState> {
        Some(MsdState { enabled, online, ..MsdState::default() })
    }

    fn gpio(table: Vec<Option<Vec<GpioItem>>>) -> Option<GpioState> {
        let mut g = GpioState::default();
        g.model.table = table;
        Some(g)
    }

    fn label_row() -> Option<Vec<GpioItem>> {
        Some(vec![GpioItem::Label("Host".into())])
    }

    #[test]
    fn device_view_hides_absent_features() {
        let v = device_view(&DeviceSnapshot::default());
        assert_eq!(v.power, ItemState::Hidden);
        assert_eq!(v.drive, ItemState::Hidden);
        assert_eq!(v.gpio, ItemState::Hidden);
        assert!(!v.settings);

        let d = DeviceSnapshot {
            online: true,
            atx: atx(false),
            msd: msd(false, true),
            gpio: gpio(vec![None, None]),
            ..DeviceSnapshot::default()
        };
        let v = device_view(&d);
        assert_eq!(v.power, ItemState::Hidden);
        assert_eq!(v.drive, ItemState::Hidden);
        assert_eq!(v.gpio, ItemState::Hidden);
        assert!(!gpio_has_rows(&GpioState::default()));
        assert!(!gpio_has_rows(&gpio(vec![Some(vec![])]).unwrap()), "an empty row shows nothing");
    }

    #[test]
    fn device_view_disabled_offline_and_storage_missing() {
        let d = DeviceSnapshot {
            online: false,
            atx: atx(true),
            msd: msd(true, true),
            gpio: gpio(vec![None, label_row()]),
            streamer: Some(StreamerSettings::default()),
            hid: Some(HidState::default()),
        };
        let v = device_view(&d);
        assert_eq!(v.power, ItemState::Disabled("Not connected"));
        assert_eq!(v.drive, ItemState::Disabled("Not connected"));
        assert_eq!(v.gpio, ItemState::Disabled("Not connected"));
        assert!(!v.settings, "settings need the connection");

        let d = DeviceSnapshot { online: true, msd: msd(true, false), ..DeviceSnapshot::default() };
        assert_eq!(device_view(&d).drive, ItemState::Disabled("Storage not found"));
        let d = DeviceSnapshot { online: false, msd: msd(true, false), ..DeviceSnapshot::default() };
        assert_eq!(device_view(&d).drive, ItemState::Disabled("Not connected"), "offline comes first");
    }

    #[test]
    fn device_view_enabled() {
        let d = DeviceSnapshot {
            online: true,
            atx: atx(true),
            msd: msd(true, true),
            gpio: gpio(vec![label_row()]),
            streamer: Some(StreamerSettings::default()),
            hid: None,
        };
        let v = device_view(&d);
        assert_eq!(v.power, ItemState::Enabled);
        assert_eq!(v.drive, ItemState::Enabled);
        assert_eq!(v.gpio, ItemState::Enabled);
        assert!(v.settings);

        let only_hid = DeviceSnapshot { online: true, hid: Some(HidState::default()), ..DeviceSnapshot::default() };
        assert!(device_view(&only_hid).settings, "an hid event alone enables the settings");
    }

    fn atx_state(power_led: bool, busy: bool) -> AtxState {
        AtxState { enabled: true, busy, power_led, hdd_led: false }
    }

    #[test]
    fn atx_actions_follow_led() {
        let off = atx_actions(&atx_state(false, false), true, false);
        assert_eq!(off, AtxActions { on: true, off: false, force_off: true, reset: true });
        let on = atx_actions(&atx_state(true, false), true, false);
        assert_eq!(on, AtxActions { on: false, off: true, force_off: true, reset: true });
    }

    #[test]
    fn atx_actions_disabled_while_in_flight() {
        let none = AtxActions::default();
        for led in [false, true] {
            assert_eq!(atx_actions(&atx_state(led, true), true, false), none, "busy");
            assert_eq!(atx_actions(&atx_state(led, false), true, true), none, "in flight");
            assert_eq!(atx_actions(&atx_state(led, false), false, false), none, "offline");
        }
    }

    #[test]
    fn led_classes_colours() {
        assert_eq!(led_classes(&atx_state(false, true)).0, "led-yellow");
        assert_eq!(led_classes(&atx_state(true, true)).0, "led-yellow");
        assert_eq!(led_classes(&atx_state(true, false)), ("led-green", "led-grey"));
        assert_eq!(led_classes(&atx_state(false, false)), ("led-grey", "led-grey"));
        let hdd = AtxState { hdd_led: true, ..atx_state(false, false) };
        assert_eq!(led_classes(&hdd), ("led-grey", "led-red"));
    }

    #[test]
    fn device_error_format() {
        assert_eq!(device_error("reset", &Error::Busy), "Couldn't reset: the PiKVM is busy with another operation");
    }

    #[test]
    fn screenshot_name_format() {
        let t = (2026, 12, 9, 14, 3, 22);
        assert_eq!(screenshot_name("work", t), "work-2026-12-09-140322.jpg");
        assert_eq!(screenshot_name("my pikvm/2", t), "my_pikvm_2-2026-12-09-140322.jpg");
        assert_eq!(screenshot_name("a:b", t), "a_b-2026-12-09-140322.jpg");
        assert_eq!(screenshot_name("", t), "pikvm-2026-12-09-140322.jpg");
    }

    #[test]
    fn screenshot_folder_per_platform() {
        use std::path::PathBuf;
        let home = PathBuf::from("/home/u");
        let pics = Some(PathBuf::from("/home/u/Bilder"));
        assert_eq!(screenshot_folder(true, pics.clone(), home.clone()), PathBuf::from("/home/u/Pictures"));
        assert_eq!(screenshot_folder(false, pics, home.clone()), PathBuf::from("/home/u/Bilder"));
        assert_eq!(screenshot_folder(false, None, home.clone()), home);
    }

    #[test]
    fn screenshot_notice_texts() {
        assert_eq!(screenshot_notice(&Ok(5)), "Screenshot saved");
        assert_eq!(screenshot_notice(&Err(Error::Unavailable)), "Couldn't save the screenshot: no video signal");
        assert!(screenshot_notice(&Err(Error::Busy)).starts_with("Couldn't save the screenshot: "));
    }
}
