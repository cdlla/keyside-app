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

/// The bar's notice for a failed device action: "Couldn't <what>: <error>".
pub fn device_error(what: &str, e: &kvmd_client::Error) -> String {
    format!("Couldn't {what}: {e}")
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

    #[test]
    fn device_error_format() {
        assert_eq!(device_error("reset", &Error::Busy), "Couldn't reset: the PiKVM is busy with another operation");
    }
}
