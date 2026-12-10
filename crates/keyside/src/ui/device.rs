//! What the PiKVM offers right now, and which of the bar's device menus that shows (spec section 5.1). Pure: no
//! widgets (only `glib::format_size`), so the rules are tested here and the bar only applies them.

use gtk::glib;
use kvmd_client::proto::device::{AtxState, GpioState, MsdState, StreamerSettings};
use kvmd_client::proto::kvmd::{HidState, Keymaps};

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
    /// The keyboard layouts `/api/hid/print` accepts (`hid_keymaps`); `None` until the event arrives.
    pub keymaps: Option<Keymaps>,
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
/// fire); otherwise "Power on…" only with the power LED off, "Power off…" only with it on, the others always.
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

/// Which Drive controls can be used now (spec section 5.5).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MsdControls {
    /// Image, mode and read-write can change.
    pub can_select: bool,
    pub can_connect: bool,
    pub can_disconnect: bool,
    /// An image can be uploaded.
    pub can_upload: bool,
    /// The selected image can be a CD-ROM (true with none selected).
    pub cdrom_allowed: bool,
    /// The drive can be made read-write: flash mode and a writable image.
    pub rw_allowed: bool,
    /// The drive can be reset: nothing is uploading (kvmd would answer 409).
    pub can_reset: bool,
    /// Why some controls are unavailable: the drive is connected, or someone else is uploading.
    pub busy_reason: Option<&'static str>,
}

/// The reason the drive's settings can't change while it is connected.
pub const DISCONNECT_TO_CHANGE: &str = "Disconnect the drive to change these.";
/// The reason this app can't upload while another client does.
pub const OTHER_UPLOAD: &str = "Another upload is in progress";

/// Applies spec section 5.5 to `m`. `online`: `/api/ws` is up; `uploading_here`: this app is uploading.
/// kvmd reports `busy` for the whole of an upload, so another client's upload is told apart from `busy` first: it
/// leaves everything unavailable with the reason "Another upload is in progress". During this app's own upload
/// everything waits without a reason; the Mass storage dialog shows its progress instead.
pub fn msd_controls(m: &MsdState, online: bool, uploading_here: bool) -> MsdControls {
    if !online || !m.online {
        return MsdControls::default();
    }
    let other_upload = m.storage.as_ref().is_some_and(|s| s.uploading.is_some()) && !uploading_here;
    if m.busy {
        return MsdControls { busy_reason: other_upload.then_some(OTHER_UPLOAD), ..MsdControls::default() };
    }
    let connected = m.drive.as_ref().is_some_and(|d| d.connected);
    let cdrom = m.drive.as_ref().is_some_and(|d| d.cdrom);
    let image = m.drive.as_ref().and_then(|d| d.image.as_ref());
    MsdControls {
        can_select: !connected,
        can_connect: !connected && image.is_some_and(|i| i.complete),
        can_disconnect: connected,
        can_reset: !other_upload && !uploading_here,
        can_upload: !connected && !other_upload && !uploading_here,
        cdrom_allowed: image.is_none_or(|i| i.cdromable),
        rw_allowed: !cdrom && image.is_some_and(|i| i.writable),
        busy_reason: if connected {
            Some(DISCONNECT_TO_CHANGE)
        } else if other_upload {
            Some(OTHER_UPLOAD)
        } else {
            None
        },
    }
}

/// Whether the image `name` can be removed now: storage online and idle, the drive disconnected, the image removable.
pub fn can_remove(m: &MsdState, name: &str) -> bool {
    m.online
        && !m.busy
        && !m.drive.as_ref().is_some_and(|d| d.connected)
        && m.storage.as_ref().and_then(|s| s.images.get(name)).is_some_and(|i| i.removable)
}

/// The Drive menu's status line.
pub fn drive_status(m: &MsdState) -> String {
    if let Some(u) = m.storage.as_ref().and_then(|s| s.uploading.as_ref()) {
        return format!("Uploading {} {}%", u.name, percent(u.done, u.size));
    }
    let Some((d, image)) = m.drive.as_ref().and_then(|d| d.image.as_ref().map(|i| (d, i))) else {
        return "No image selected".into();
    };
    let mode = if d.cdrom { "CD-ROM" } else { "Flash" };
    let rw = if d.rw { " · read-write" } else { "" };
    let connected = if d.connected { "connected" } else { "not connected" };
    format!("{} · {mode}{rw} · {connected}", image.name)
}

/// `done` of `total` as a whole percentage, 0 to 100 (0 for an empty total).
pub fn percent(done: u64, total: u64) -> u8 {
    if total == 0 { 0 } else { (u128::from(done.min(total)) * 100 / u128::from(total)) as u8 }
}

/// Why an image can't be uploaded now; each shows as a bar notice and no request is made (spec section 5.5).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UploadProblem {
    /// kvmd's name rules (section 4.4) leave nothing usable.
    BadName,
    /// An image with this name is already stored.
    Exists(String),
    /// The root partition has less free space than the file needs.
    NoSpace {
        need: u64,
        free: u64,
    },
    DriveConnected,
    /// An upload (this app's or another client's) is running.
    OtherUpload,
    /// kvmd is busy with another storage operation (connecting the drive, say).
    Busy,
    /// `/api/ws` is down ("Not connected") or kvmd can't see its storage ("Storage not found").
    Unavailable(&'static str),
}

impl UploadProblem {
    pub fn message(&self) -> String {
        match self {
            UploadProblem::BadName => "This file name can't be used on the PiKVM".into(),
            UploadProblem::Exists(name) => format!("An image named {name} is already on the PiKVM. Remove it first."),
            UploadProblem::NoSpace { need, free } => format!(
                "Not enough space on the PiKVM: {} needed, {} free.",
                glib::format_size(*need),
                glib::format_size(*free)
            ),
            UploadProblem::DriveConnected => "Disconnect the drive before uploading".into(),
            UploadProblem::OtherUpload => OTHER_UPLOAD.into(),
            UploadProblem::Busy => "The drive is busy. Try again shortly.".into(),
            UploadProblem::Unavailable(reason) => (*reason).into(),
        }
    }
}

/// The longest image name kvmd accepts, in characters.
const MAX_IMAGE_NAME: usize = 255;

/// The name a local file gets in kvmd's storage, by kvmd's rules (section 4.4): trimmed, not empty, no `/` or NUL,
/// no leading `.`, not `lost+found`; control characters become `_`, and it is cut to 255 characters. `None` when
/// the name can't be used.
pub fn upload_name(file_name: &str) -> Option<String> {
    let name = file_name.trim();
    if name.is_empty() || name.contains(['/', '\0']) || name.starts_with('.') || name == "lost+found" {
        return None;
    }
    Some(name.chars().map(|c| if c.is_control() { '_' } else { c }).take(MAX_IMAGE_NAME).collect())
}

/// The pre-checks before uploading the local file `file_name` of `size` bytes (spec section 5.5): the image name
/// it gets, or why it can't be uploaded now. `online`: `/api/ws` is up; `uploading_here`: this app is uploading.
/// The space check needs the root partition (`parts[""]`) and is skipped without it.
pub fn upload_check(
    m: &MsdState,
    online: bool,
    uploading_here: bool,
    file_name: &str,
    size: u64,
) -> Result<String, UploadProblem> {
    if !online {
        return Err(UploadProblem::Unavailable(NOT_CONNECTED));
    }
    let Some(storage) = m.storage.as_ref().filter(|_| m.online) else {
        return Err(UploadProblem::Unavailable(STORAGE_NOT_FOUND));
    };
    // kvmd reports `busy` for the whole of an upload: an upload is told apart first.
    if uploading_here || storage.uploading.is_some() {
        return Err(UploadProblem::OtherUpload);
    }
    if m.busy {
        return Err(UploadProblem::Busy);
    }
    if m.drive.as_ref().is_some_and(|d| d.connected) {
        return Err(UploadProblem::DriveConnected);
    }
    let name = upload_name(file_name).ok_or(UploadProblem::BadName)?;
    if storage.images.contains_key(&name) {
        return Err(UploadProblem::Exists(name));
    }
    if let Some(root) = storage.parts.get("")
        && size > root.free
    {
        return Err(UploadProblem::NoSpace { need: size, free: root.free });
    }
    Ok(name)
}

/// The Mass storage dialog's progress text: "<name> — <sent> of <total> (<n>%)".
pub fn upload_progress_text(name: &str, sent: u64, total: u64) -> String {
    format!("{name} — {} of {} ({}%)", glib::format_size(sent), glib::format_size(total), percent(sent, total))
}

/// Whether disconnecting asks first: only a connected read-write flash drive risks the remote's unwritten data.
pub fn needs_disconnect_confirm(m: &MsdState) -> bool {
    m.drive.as_ref().is_some_and(|d| d.connected && !d.cdrom && d.rw)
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
    use kvmd_client::proto::kvmd::{KvmdEvent, parse_kvmd_text};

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
            keymaps: None,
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
            keymaps: None,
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
        assert_eq!(screenshot_notice(&Err(Error::TimedOut)), "Couldn't save the screenshot: timed out");
    }

    /// The MSD state of spec section 4.4, without the upload.
    fn msd_fixture() -> MsdState {
        let text = r#"{"event_type":"msd","event":{"enabled": true, "online": true, "busy": false,
                 "drive": {"image": {"name": "debian.iso", "size": 657457152, "mod_ts": 1.7e9, "writable": false,
                                     "cdromable": true, "removable": true, "complete": true, "in_storage": true,
                                     "url": null, "proto": "file"},
                           "connected": false, "cdrom": true, "rw": false},
                 "storage": {"images": {"debian.iso": {"size": 657457152, "mod_ts": 1.7e9, "writable": false,
                                                       "cdromable": true, "removable": true, "complete": true},
                                        "static.img": {"size": 1048576, "mod_ts": 1.7e9, "writable": true,
                                                       "cdromable": true, "removable": false, "complete": true}},
                             "parts": {"": {"size": 30000000000, "free": 20000000000, "writable": true}},
                             "downloading": null, "uploading": null}}}"#;
        let KvmdEvent::Msd(v) = parse_kvmd_text(text).expect("parses") else { panic!("not an msd event") };
        let mut m = MsdState::default();
        m.apply(&v);
        m
    }

    fn drive_mut(m: &mut MsdState) -> &mut kvmd_client::proto::device::MsdDrive {
        m.drive.as_mut().unwrap()
    }

    fn uploading(m: &mut MsdState, name: &str, size: u64, done: u64) {
        m.storage.as_mut().unwrap().uploading =
            Some(kvmd_client::proto::device::MsdTransfer { name: name.into(), size, done });
    }

    #[test]
    fn msd_controls_disconnected_with_image() {
        let c = msd_controls(&msd_fixture(), true, false);
        assert!(c.can_select && c.can_connect && c.can_upload);
        assert!(!c.can_disconnect);
        assert!(c.cdrom_allowed);
        assert!(!c.rw_allowed, "CD-ROM mode is read-only");
        assert_eq!(c.busy_reason, None);

        let mut flash = msd_fixture();
        drive_mut(&mut flash).cdrom = false;
        assert!(!msd_controls(&flash, true, false).rw_allowed, "debian.iso isn't writable");
        let img = drive_mut(&mut flash).image.as_mut().unwrap();
        img.writable = true;
        img.cdromable = false;
        let c = msd_controls(&flash, true, false);
        assert!(c.rw_allowed);
        assert!(!c.cdrom_allowed);

        let mut none = msd_fixture();
        drive_mut(&mut none).image = None;
        let c = msd_controls(&none, true, false);
        assert!(!c.can_connect, "nothing to connect");
        assert!(c.cdrom_allowed, "no image: CD-ROM allowed");

        let mut partial = msd_fixture();
        drive_mut(&mut partial).image.as_mut().unwrap().complete = false;
        assert!(!msd_controls(&partial, true, false).can_connect, "an incomplete image can't be connected");

        assert!(!msd_controls(&msd_fixture(), true, true).can_upload, "this app is uploading");
    }

    #[test]
    fn msd_controls_reset_rules() {
        let idle = msd_fixture();
        assert!(msd_controls(&idle, true, false).can_reset, "disconnected, idle");
        let mut connected = msd_fixture();
        drive_mut(&mut connected).connected = true;
        assert!(msd_controls(&connected, true, false).can_reset, "connected, idle");
        let mut busy = msd_fixture();
        busy.busy = true;
        assert!(!msd_controls(&busy, true, false).can_reset, "busy");
        let mut offline = msd_fixture();
        offline.online = false;
        assert!(!msd_controls(&offline, true, false).can_reset, "storage offline");
        assert!(!msd_controls(&idle, false, false).can_reset, "/api/ws down");
        assert!(!msd_controls(&idle, true, true).can_reset, "uploading here");
        let mut other = msd_fixture();
        uploading(&mut other, "new.iso", 1000, 500);
        assert!(!other.busy);
        assert!(!msd_controls(&other, true, false).can_reset, "another client's upload, busy not yet reported");
    }

    #[test]
    fn msd_controls_connected() {
        let mut m = msd_fixture();
        drive_mut(&mut m).connected = true;
        let c = msd_controls(&m, true, false);
        assert!(c.can_disconnect);
        assert!(!c.can_select && !c.can_connect && !c.can_upload);
        assert_eq!(c.busy_reason, Some("Disconnect the drive to change these."));
    }

    #[test]
    fn msd_controls_busy_or_offline() {
        let none = MsdControls::default();
        let mut busy = msd_fixture();
        busy.busy = true;
        assert_eq!(msd_controls(&busy, true, false), none, "busy");
        assert_eq!(msd_controls(&msd_fixture(), false, false), none, "/api/ws down");
        let mut storage_offline = msd_fixture();
        storage_offline.online = false;
        assert_eq!(msd_controls(&storage_offline, true, false), none, "storage offline");
        assert_eq!(msd_controls(&MsdState::default(), true, false), none, "no MSD");
    }

    #[test]
    fn msd_controls_other_upload() {
        let mut m = msd_fixture();
        uploading(&mut m, "new.iso", 1000, 500);
        let c = msd_controls(&m, true, false);
        assert!(!c.can_upload);
        assert!(c.can_select, "selecting still works");
        assert_eq!(c.busy_reason, Some("Another upload is in progress"));
        assert_eq!(msd_controls(&m, true, true).busy_reason, None, "this app's own upload");
    }

    #[test]
    fn can_remove_rules() {
        let mut m = msd_fixture();
        assert!(!can_remove(&m, "static.img"), "not removable");
        assert!(can_remove(&m, "debian.iso"));
        assert!(!can_remove(&m, "missing.iso"));
        drive_mut(&mut m).connected = true;
        assert!(!can_remove(&m, "debian.iso"), "connected");
        let mut busy = msd_fixture();
        busy.busy = true;
        assert!(!can_remove(&busy, "debian.iso"), "busy");
        let mut offline = msd_fixture();
        offline.online = false;
        assert!(!can_remove(&offline, "debian.iso"), "offline");
    }

    #[test]
    fn drive_status_texts() {
        let mut m = msd_fixture();
        assert_eq!(drive_status(&m), "debian.iso · CD-ROM · not connected");
        {
            let d = drive_mut(&mut m);
            d.cdrom = false;
            d.rw = true;
            d.connected = true;
        }
        assert_eq!(drive_status(&m), "debian.iso · Flash · read-write · connected");
        drive_mut(&mut m).rw = false;
        assert_eq!(drive_status(&m), "debian.iso · Flash · connected");
        drive_mut(&mut m).image = None;
        assert_eq!(drive_status(&m), "No image selected");
        assert_eq!(drive_status(&MsdState::default()), "No image selected");
        uploading(&mut m, "new.iso", 1000, 500);
        assert_eq!(drive_status(&m), "Uploading new.iso 50%");
        uploading(&mut m, "empty.iso", 0, 0);
        assert_eq!(drive_status(&m), "Uploading empty.iso 0%");
    }

    #[test]
    fn upload_name_rules() {
        assert_eq!(upload_name("debian.iso").as_deref(), Some("debian.iso"));
        assert_eq!(upload_name(" x.iso ").as_deref(), Some("x.iso"));
        for bad in [".hidden", "", "   ", "lost+found", "a/b", "a\0b"] {
            assert_eq!(upload_name(bad), None, "{bad:?}");
        }
        assert_eq!(upload_name("a\u{7}b.img").as_deref(), Some("a_b.img"));
        let long = "é".repeat(300);
        let cut = upload_name(&long).unwrap();
        assert_eq!(cut.chars().count(), 255);
    }

    fn with_root(m: &mut MsdState, free: u64) {
        let root = kvmd_client::proto::device::MsdPart { size: 30_000_000_000, free, writable: true };
        m.storage.as_mut().unwrap().parts.insert(String::new(), root);
    }

    #[test]
    fn upload_check_problems() {
        let m = msd_fixture();
        assert_eq!(upload_check(&m, true, false, " new.iso", 1000), Ok("new.iso".into()));
        assert_eq!(upload_check(&m, true, false, ".x", 1000), Err(UploadProblem::BadName));
        assert_eq!(upload_check(&m, true, false, "debian.iso", 1000), Err(UploadProblem::Exists("debian.iso".into())));

        let mut small = msd_fixture();
        with_root(&mut small, 500);
        assert_eq!(
            upload_check(&small, true, false, "new.iso", 1000),
            Err(UploadProblem::NoSpace { need: 1000, free: 500 })
        );
        assert_eq!(upload_check(&small, true, false, "new.iso", 500), Ok("new.iso".into()), "fits exactly");

        let mut connected = msd_fixture();
        drive_mut(&mut connected).connected = true;
        assert_eq!(upload_check(&connected, true, false, "new.iso", 1), Err(UploadProblem::DriveConnected));

        let mut other = msd_fixture();
        uploading(&mut other, "other.iso", 1000, 10);
        other.busy = true;
        assert_eq!(upload_check(&other, true, false, "new.iso", 1), Err(UploadProblem::OtherUpload));
        assert_eq!(upload_check(&m, true, true, "new.iso", 1), Err(UploadProblem::OtherUpload), "this app's upload");
        let mut busy = msd_fixture();
        busy.busy = true;
        assert_eq!(upload_check(&busy, true, false, "new.iso", 1), Err(UploadProblem::Busy), "busy, no upload");

        assert_eq!(upload_check(&m, false, false, "new.iso", 1), Err(UploadProblem::Unavailable(NOT_CONNECTED)));
        let mut offline = msd_fixture();
        offline.online = false;
        assert_eq!(
            upload_check(&offline, true, false, "new.iso", 1),
            Err(UploadProblem::Unavailable(STORAGE_NOT_FOUND))
        );
    }

    #[test]
    fn upload_check_without_parts_skips_space() {
        let mut m = msd_fixture();
        m.storage.as_mut().unwrap().parts.clear();
        assert_eq!(upload_check(&m, true, false, "huge.iso", u64::MAX), Ok("huge.iso".into()));
    }

    #[test]
    fn upload_problem_messages() {
        assert_eq!(UploadProblem::BadName.message(), "This file name can't be used on the PiKVM");
        assert_eq!(
            UploadProblem::Exists("a.iso".into()).message(),
            "An image named a.iso is already on the PiKVM. Remove it first."
        );
        assert_eq!(
            UploadProblem::NoSpace { need: 2_000_000, free: 1_000 }.message(),
            "Not enough space on the PiKVM: 2.0\u{a0}MB needed, 1.0\u{a0}kB free."
        );
        assert_eq!(UploadProblem::DriveConnected.message(), "Disconnect the drive before uploading");
        assert_eq!(UploadProblem::OtherUpload.message(), "Another upload is in progress");
        assert_eq!(UploadProblem::Busy.message(), "The drive is busy. Try again shortly.");
        assert_eq!(UploadProblem::Unavailable(NOT_CONNECTED).message(), "Not connected");
    }

    #[test]
    fn upload_progress_text_format() {
        let t = upload_progress_text("a.iso", 500, 1000);
        assert!(t.contains("50%"), "{t}");
        assert_eq!(t, "a.iso — 500 bytes of 1.0\u{a0}kB (50%)");
        assert!(upload_progress_text("e.iso", 0, 0).ends_with("(0%)"));
    }

    #[test]
    fn msd_controls_another_client_uploading_while_busy() {
        // kvmd reports `busy` for the whole of an upload.
        let mut m = msd_fixture();
        uploading(&mut m, "new.iso", 1000, 500);
        m.busy = true;
        let c = msd_controls(&m, true, false);
        assert!(!c.can_upload && !c.can_select && !c.can_connect);
        assert_eq!(c.busy_reason, Some("Another upload is in progress"));
        let own = msd_controls(&m, true, true);
        assert_eq!(own, MsdControls::default(), "this app's own upload: everything waits, no other-upload reason");
    }

    #[test]
    fn disconnect_confirm_only_for_rw_flash() {
        let mut m = msd_fixture();
        assert!(!needs_disconnect_confirm(&m), "not connected");
        drive_mut(&mut m).connected = true;
        assert!(!needs_disconnect_confirm(&m), "CD-ROM");
        drive_mut(&mut m).cdrom = false;
        assert!(!needs_disconnect_confirm(&m), "read-only flash");
        drive_mut(&mut m).rw = true;
        assert!(needs_disconnect_confirm(&m), "read-write flash");
        drive_mut(&mut m).connected = false;
        assert!(!needs_disconnect_confirm(&m), "disconnected");
    }
}
