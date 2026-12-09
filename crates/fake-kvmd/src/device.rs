//! The fake's device model: ATX, MSD, GPIO, HID settings and streamer settings.
//!
//! It follows kvmd's plugins (the `gpio` ATX, the OTG MSD, user GPIO, the OTG HID, the streamer): the same
//! state JSON, the same parameter validation, the same exception names, `error_msg` texts and statuses. It holds
//! no HTTP types: [`DeviceModel::handle`] takes a path and a query and returns a status and a JSON reply.

use std::collections::BTreeMap;

use serde_json::{Value, json};

use crate::server::FakeOptions;

/// kvmd's `cdromable`: the image fits the CD-ROM size limit.
const CDROM_MAX: u64 = 33_957_083_136;
const KEYBOARD_OUTPUTS: &[&str] = &["usb", "ps2", "disabled"];
const MOUSE_OUTPUTS: &[&str] = &["usb", "usb_win98", "usb_rel", "ps2", "disabled"];
/// What the fake's OTG HID offers (`mouse_alt` configured). The keyboard offers nothing.
const MOUSE_AVAILABLE: &[&str] = &["usb", "usb_rel"];

/// A failed request: HTTP status, kvmd exception class and its message.
#[derive(Debug)]
struct Fail {
    status: u16,
    error: &'static str,
    msg: String,
}

type Res<T = ()> = Result<T, Fail>;

/// An `OperationError` (400).
fn op(error: &'static str, msg: &str) -> Fail {
    Fail { status: 400, error, msg: msg.into() }
}

/// kvmd's `raise_error`: a `ValidatorError` (400).
fn invalid(arg: Option<&str>, name: &str) -> Fail {
    let arg = arg.map_or_else(|| "None".to_string(), |a| format!("{a:?}"));
    Fail { status: 400, error: "ValidatorError", msg: format!("The argument {arg} is not a valid {name}") }
}

/// kvmd's `check_string_in_list` (stripped, lowercased).
fn valid_in(arg: Option<&str>, name: &str, variants: &[&'static str]) -> Res<&'static str> {
    let v = arg.map(|a| a.trim().to_lowercase());
    v.and_then(|v| variants.iter().copied().find(|c| *c == v)).ok_or_else(|| invalid(arg, name))
}

/// kvmd's `valid_bool`.
fn valid_bool(arg: Option<&str>) -> Res<bool> {
    Ok(matches!(valid_in(arg, "bool", &["1", "true", "yes", "0", "false", "no"])?, "1" | "true" | "yes"))
}

fn opt_bool(arg: Option<&str>) -> Res<Option<bool>> {
    arg.map(|a| valid_bool(Some(a))).transpose()
}

/// kvmd's `check_number_in_range` for integers.
fn valid_int(arg: &str, name: &str, min: i64, max: i64) -> Res<i64> {
    let v: i64 = arg.trim().parse().map_err(|_| invalid(Some(arg), name))?;
    if (min..=max).contains(&v) { Ok(v) } else { Err(invalid(Some(arg), &format!("{name} (min={min}, max={max})"))) }
}

/// kvmd's `valid_float_f0`: a float >= 0.
fn valid_float_f0(arg: &str) -> Res<f64> {
    arg.trim().parse::<f64>().ok().filter(|v| v.is_finite() && *v >= 0.0).ok_or_else(|| invalid(Some(arg), "float"))
}

/// kvmd's `valid_msd_image_name` (`valid_printable_filename`).
fn valid_image_name(arg: Option<&str>) -> Res<String> {
    let name = "MSD image name";
    let s = arg.map(str::trim).filter(|s| !s.is_empty()).ok_or_else(|| invalid(arg, name))?;
    if s.contains(['/', '\0']) || s.starts_with('.') || s == "lost+found" {
        return Err(invalid(arg, name));
    }
    Ok(s.chars().take(255).map(|c| if c.is_control() { '_' } else { c }).collect())
}

fn valid_channel(arg: Option<&str>) -> Res<&str> {
    arg.filter(|a| !a.is_empty()).ok_or_else(|| invalid(arg, "GPIO channel"))
}

struct Atx {
    enabled: bool,
    busy: bool,
    power: bool,
    hdd: bool,
}

struct Image {
    size: u64,
    writable: bool,
    removable: bool,
    /// False while it is uploading, or when an upload ended short and the image was kept.
    complete: bool,
}

impl Image {
    fn cdromable(&self) -> bool {
        self.size < CDROM_MAX
    }

    fn json(&self) -> Value {
        json!({
            "size": self.size, "mod_ts": 1_700_000_000.0, "writable": self.writable,
            "cdromable": self.cdromable(), "removable": self.removable, "complete": self.complete,
        })
    }
}

struct Msd {
    images: BTreeMap<String, Image>,
    part_size: u64,
    free: u64,
    image: Option<String>,
    connected: bool,
    cdrom: bool,
    rw: bool,
    /// The running `/api/msd/write`.
    uploading: Option<Uploading>,
}

/// `storage.uploading`.
struct Uploading {
    name: String,
    size: u64,
    written: u64,
}

/// One `/api/msd/write` the fake accepted, as `FakeKvmd::uploads` reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FakeUpload {
    pub name: String,
    /// The request's `Content-Length`.
    pub size: u64,
    /// Bytes received so far.
    pub written: u64,
    /// SHA-256 of the bytes received; final once the upload ended.
    pub sha256: [u8; 32],
    /// The upload ended with `written == size`.
    pub complete: bool,
    /// The upload ended short and `remove_incomplete` removed the image.
    pub removed: bool,
}

/// An accepted `/api/msd/write`, to pass back to [`DeviceModel::msd_write_end`].
pub(crate) struct WriteTicket {
    pub(crate) index: usize,
    pub(crate) name: String,
    pub(crate) size: u64,
    remove_incomplete: bool,
    activate: bool,
}

impl Msd {
    /// kvmd holds its busy lock for the whole of an upload: other MSD operations are refused meanwhile.
    fn check_idle(&self) -> Res {
        if self.uploading.is_some() {
            return Err(Fail { status: 409, error: "MsdIsBusyError", msg: "Performing another MSD operation".into() });
        }
        Ok(())
    }

    fn check_disconnected(&self) -> Res {
        if self.connected {
            return Err(op("MsdConnectedError", "MSD is connected to Server, but shouldn't for this operation"));
        }
        Ok(())
    }

    fn unknown_image() -> Fail {
        op("MsdUnknownImageError", "The image is not found in the storage")
    }

    /// kvmd's flag coercions: no CD-ROM for big images, no writes to read-only images or CD-ROMs.
    fn coerce(&mut self) {
        if let Some(img) = self.image.as_ref().and_then(|n| self.images.get(n)) {
            self.cdrom &= img.cdromable();
            self.rw &= img.writable;
        }
        self.rw &= !self.cdrom;
    }

    fn drive_json(&self) -> Value {
        let image = self.image.as_ref().and_then(|n| self.images.get(n).map(|i| (n, i))).map(|(n, i)| {
            let mut v = i.json();
            let o = v.as_object_mut().unwrap();
            o.insert("name".into(), json!(n));
            o.insert("in_storage".into(), json!(true));
            o.insert("url".into(), Value::Null);
            o.insert("proto".into(), json!("file"));
            v
        });
        json!({"image": image, "connected": self.connected, "cdrom": self.cdrom, "rw": self.rw})
    }
}

struct GpioOutput {
    switch: bool,
    /// Configured pulse delay; zero means pulsing is not supported.
    pulse: f64,
    pin: &'static str,
    state: bool,
}

/// Streamer parameters. The H.264 pair only exists when the streamer supports H.264.
struct Params {
    resolution: &'static str,
    quality: i64,
    desired_fps: i64,
    h264_bitrate: i64,
    h264_gop: i64,
}

pub(crate) struct DeviceModel {
    device_events: bool,
    keymaps: bool,
    pub(crate) mouse_absolute: bool,
    pub(crate) source_online: bool,
    atx: Atx,
    /// `None`: the `disabled` MSD plugin.
    msd: Option<Msd>,
    /// Empty when user GPIO is not configured.
    gpio: BTreeMap<String, GpioOutput>,
    hid_connected: Option<bool>,
    jiggler_active: bool,
    h264: bool,
    /// The resolutions the streamer offers; empty without `features.resolution`.
    resolutions: Vec<&'static str>,
    params: Params,
    /// Every accepted `/api/msd/write`, in order.
    uploads: Vec<FakeUpload>,
}

/// The layouts of a device with `FakeOptions::keymaps`.
const KEYMAPS: [&str; 3] = ["de", "en-us", "fr"];
const KEYMAP_DEFAULT: &str = "en-us";

const OK: &str = r#"{"ok":true,"result":{}}"#;

/// The resolutions of a streamer with `FakeOptions::streamer_resolution`.
const RESOLUTIONS: [&str; 3] = ["640x480", "1280x720", "1920x1080"];

/// kvmd's `valid_stream_resolution`: `<width>x<height>`, both positive.
fn valid_resolution(arg: &str) -> Res<&str> {
    let ok = arg.split_once('x').is_some_and(|(w, h)| {
        [w, h].iter().all(|n| !n.is_empty() && !n.starts_with('0') && n.bytes().all(|b| b.is_ascii_digit()))
    });
    if ok { Ok(arg) } else { Err(invalid(Some(arg), "resolution")) }
}

impl DeviceModel {
    pub(crate) fn new(opts: &FakeOptions) -> DeviceModel {
        let images = BTreeMap::from([
            ("debian.iso".to_string(), Image { size: 657_457_152, writable: false, removable: true, complete: true }),
            ("static.img".to_string(), Image { size: 1_048_576, writable: true, removable: false, complete: true }),
        ]);
        let gpio = if opts.gpio {
            BTreeMap::from([
                ("relay1".to_string(), GpioOutput { switch: true, pulse: 0.0, pin: "6", state: false }),
                ("button1".to_string(), GpioOutput { switch: false, pulse: 0.1, pin: "7", state: false }),
            ])
        } else {
            BTreeMap::new()
        };
        DeviceModel {
            device_events: opts.device_events,
            keymaps: opts.keymaps,
            mouse_absolute: opts.mouse_absolute,
            source_online: opts.source_online,
            atx: Atx { enabled: opts.atx, busy: false, power: false, hdd: false },
            msd: opts.msd.then_some(Msd {
                images,
                part_size: 30_000_000_000,
                free: 20_000_000_000,
                image: None,
                connected: false,
                cdrom: true,
                rw: false,
                uploading: None,
            }),
            gpio,
            hid_connected: opts.hid_connected,
            jiggler_active: false,
            h264: opts.features_h264,
            resolutions: if opts.streamer_resolution { RESOLUTIONS.to_vec() } else { Vec::new() },
            params: Params {
                resolution: RESOLUTIONS[1],
                quality: 80,
                desired_fps: 40,
                h264_bitrate: 5000,
                h264_gop: 30,
            },
            uploads: Vec::new(),
        }
    }

    /// Whether this device has `path`: a minimal device (no device events) has no ATX, MSD or GPIO API.
    pub(crate) fn has_route(&self, path: &str) -> bool {
        self.device_events || !["/api/atx/", "/api/msd/", "/api/gpio/"].iter().any(|p| path.starts_with(p))
    }

    /// Runs one action route. Returns the status and kvmd's JSON reply.
    pub(crate) fn handle(&mut self, path: &str, query: &str) -> (u16, Value) {
        let q: Vec<(String, String)> = form_urlencoded::parse(query.as_bytes()).into_owned().collect();
        let get = |k: &str| q.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
        let res = match path {
            "/api/atx/power" => self.atx_power(get("action"), get("wait")),
            "/api/atx/click" => self.atx_click_route(get("button"), get("wait")),
            "/api/msd/set_params" => self.msd_set_params(get("image"), get("cdrom"), get("rw")),
            "/api/msd/set_connected" => self.msd_set_connected(get("connected")),
            "/api/msd/remove" => self.msd_remove(get("image")),
            "/api/gpio/switch" => self.gpio_switch(get("channel"), get("state"), get("wait")),
            "/api/gpio/pulse" => self.gpio_pulse(get("channel"), get("delay"), get("wait")),
            "/api/hid/set_params" => self.hid_set_params(get("keyboard_output"), get("mouse_output"), get("jiggler")),
            "/api/hid/set_connected" => self.hid_set_connected(get("connected")),
            "/api/hid/reset" | "/api/streamer/reset" => Ok(()),
            "/api/msd/reset" => self.msd_reset(),
            "/api/streamer/set_params" => self.streamer_set_params(&get),
            _ => return (404, Value::Null),
        };
        match res {
            Ok(()) => (200, serde_json::from_str(OK).unwrap()),
            Err(f) => (f.status, fail_json(&f)),
        }
    }

    // ------------------------------------------------------------------ ATX

    fn atx_enabled(&self) -> Res {
        if !self.atx.enabled {
            return Err(op("AtxDisabledError", "ATX is disabled"));
        }
        Ok(())
    }

    fn atx_power(&mut self, action: Option<&str>, wait: Option<&str>) -> Res {
        let action = valid_in(action, "ATX power action", &["on", "off", "off_hard", "reset_hard"])?;
        opt_bool(wait)?;
        self.atx_enabled()?;
        // Each action clicks only when the power LED says it is needed.
        match (action, self.atx.power) {
            ("on", false) => self.atx_click("power"),
            ("off", true) => self.atx_click("power"),
            ("off_hard", true) => self.atx_click("power_long"),
            ("reset_hard", true) => self.atx_click("reset"),
            _ => Ok(()),
        }
    }

    fn atx_click_route(&mut self, button: Option<&str>, wait: Option<&str>) -> Res {
        let button = valid_in(button, "ATX button", &["power", "power_long", "reset"])?;
        opt_bool(wait)?;
        self.atx_enabled()?;
        self.atx_click(button)
    }

    /// The host reacts at once: a power click toggles the LED, a long press turns it off.
    fn atx_click(&mut self, button: &str) -> Res {
        if self.atx.busy {
            return Err(Fail {
                status: 409,
                error: "AtxIsBusyError",
                msg: "Performing another ATX operation, please try again later".into(),
            });
        }
        match button {
            "power" => self.atx.power = !self.atx.power,
            "power_long" => self.atx.power = false,
            _ => {}
        }
        Ok(())
    }

    // ------------------------------------------------------------------ MSD

    fn msd_mut(&mut self) -> Res<&mut Msd> {
        self.msd.as_mut().ok_or_else(|| op("MsdDisabledError", "MSD is disabled"))
    }

    fn msd_set_params(&mut self, image: Option<&str>, cdrom: Option<&str>, rw: Option<&str>) -> Res {
        // An empty `image=` ejects.
        let image = image.map(|v| if v.trim().is_empty() { Ok(None) } else { valid_image_name(Some(v)).map(Some) });
        let image = image.transpose()?;
        let (cdrom, rw) = (opt_bool(cdrom)?, opt_bool(rw)?);
        let msd = self.msd_mut()?;
        msd.check_idle()?;
        msd.check_disconnected()?;
        if let Some(name) = image {
            if let Some(n) = &name
                && !msd.images.contains_key(n)
            {
                return Err(Msd::unknown_image());
            }
            msd.image = name;
        }
        if let Some(c) = cdrom {
            msd.cdrom = c;
        }
        if let Some(r) = rw {
            msd.rw = r;
        }
        msd.coerce();
        Ok(())
    }

    fn msd_set_connected(&mut self, connected: Option<&str>) -> Res {
        let connected = valid_bool(connected)?;
        let msd = self.msd_mut()?;
        msd.check_idle()?;
        if connected {
            msd.check_disconnected()?;
            match &msd.image {
                None => return Err(op("MsdImageNotSelected", "The image is not selected")),
                Some(n) if !msd.images.contains_key(n) => return Err(Msd::unknown_image()),
                Some(_) => {}
            }
        } else if !msd.connected {
            return Err(op(
                "MsdDisconnectedError",
                "MSD is disconnected from Server, but should be for this operation",
            ));
        }
        msd.connected = connected;
        Ok(())
    }

    /// kvmd's `/api/msd/reset`: refused during an upload, else the drive is disconnected. Like kvmd's reported
    /// state, the selected image and the CD-ROM and read-write flags are kept (kvmd clears only the gadget's).
    fn msd_reset(&mut self) -> Res {
        let msd = self.msd_mut()?;
        msd.check_idle()?;
        msd.connected = false;
        Ok(())
    }

    fn msd_remove(&mut self, image: Option<&str>) -> Res {
        let name = valid_image_name(image)?;
        let msd = self.msd_mut()?;
        msd.check_idle()?;
        msd.check_disconnected()?;
        let img = msd.images.get(&name).ok_or_else(Msd::unknown_image)?;
        if !img.removable {
            return Err(op("MsdImageStaticError", "This image can't be removed"));
        }
        msd.free = (msd.free + img.size).min(msd.part_size);
        msd.images.remove(&name);
        if msd.image.as_deref() == Some(&name) {
            msd.image = None;
        }
        Ok(())
    }

    /// Starts `/api/msd/write` with `query` and the request's `Content-Length`: adds the image as incomplete and
    /// marks it uploading. On refusal returns the status and kvmd's JSON reply.
    pub(crate) fn msd_write_begin(
        &mut self,
        query: &str,
        content_length: Option<&str>,
    ) -> Result<WriteTicket, (u16, Value)> {
        self.write_begin(query, content_length).map_err(|f| (f.status, fail_json(&f)))
    }

    fn write_begin(&mut self, query: &str, content_length: Option<&str>) -> Res<WriteTicket> {
        let q: Vec<(String, String)> = form_urlencoded::parse(query.as_bytes()).into_owned().collect();
        let get = |k: &str| q.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
        let name = valid_image_name(get("image"))?;
        let remove_incomplete = opt_bool(get("remove_incomplete"))?.unwrap_or(false);
        let activate = opt_bool(get("activate"))?.unwrap_or(false);
        let size = content_length.ok_or_else(|| invalid(None, "int (min=0)"))?;
        let size = valid_int(size, "int", 0, i64::MAX)? as u64;
        let index = self.uploads.len();
        let msd = self.msd_mut()?;
        msd.check_disconnected()?;
        if msd.images.contains_key(&name) {
            return Err(op("MsdImageExistsError", "This image is already exists"));
        }
        if msd.uploading.is_some() {
            return Err(Fail { status: 409, error: "MsdIsBusyError", msg: "Performing another MSD operation".into() });
        }
        // kvmd's `__is_writable`: an `.iso` (any case) is never writable.
        let writable = !name.to_lowercase().ends_with(".iso");
        msd.images.insert(name.clone(), Image { size, writable, removable: true, complete: false });
        msd.free = msd.free.saturating_sub(size);
        msd.uploading = Some(Uploading { name: name.clone(), size, written: 0 });
        self.uploads.push(FakeUpload {
            name: name.clone(),
            size,
            written: 0,
            sha256: [0; 32],
            complete: false,
            removed: false,
        });
        Ok(WriteTicket { index, name, size, remove_incomplete, activate })
    }

    /// Records the bytes received so far by the running upload. Broadcasting is the caller's.
    pub(crate) fn msd_write_progress(&mut self, written: u64) {
        if let Some(u) = self.msd.as_mut().and_then(|m| m.uploading.as_mut()) {
            u.written = written;
        }
    }

    /// Ends the upload `t`: marks the image complete (and selects it with `activate`), or removes it when it ended
    /// short with `remove_incomplete`. Returns kvmd's reply.
    pub(crate) fn msd_write_end(&mut self, t: &WriteTicket, written: u64, sha256: [u8; 32]) -> Value {
        let complete = written == t.size;
        let mut removed = false;
        if let Some(msd) = self.msd.as_mut() {
            msd.uploading = None;
            if complete {
                if let Some(img) = msd.images.get_mut(&t.name) {
                    img.complete = true;
                }
                if t.activate && !msd.connected {
                    msd.image = Some(t.name.clone());
                    msd.coerce();
                }
            } else if t.remove_incomplete {
                msd.images.remove(&t.name);
                msd.free = (msd.free + t.size).min(msd.part_size);
                removed = true;
            }
        }
        if let Some(u) = self.uploads.get_mut(t.index) {
            (u.written, u.sha256, u.complete, u.removed) = (written, sha256, complete, removed);
        }
        json!({"ok": true, "result": {"image": {"name": t.name, "size": t.size, "written": written}}})
    }

    // ------------------------------------------------------------------ GPIO

    fn gpio_out(&mut self, channel: &str) -> Res<&mut GpioOutput> {
        self.gpio.get_mut(channel).ok_or_else(|| op("GpioChannelNotFoundError", "GPIO channel is not found"))
    }

    fn gpio_switch(&mut self, channel: Option<&str>, state: Option<&str>, wait: Option<&str>) -> Res {
        let channel = valid_channel(channel)?;
        let state = valid_bool(state)?;
        opt_bool(wait)?;
        let out = self.gpio_out(channel)?;
        if !out.switch {
            return Err(op("GpioSwitchNotSupported", "This GPIO channel does not support switching"));
        }
        out.state = state;
        Ok(())
    }

    /// A pulse ends before anyone could see it, so only the request record shows it.
    fn gpio_pulse(&mut self, channel: Option<&str>, delay: Option<&str>, wait: Option<&str>) -> Res {
        let channel = valid_channel(channel)?;
        delay.map(valid_float_f0).transpose()?;
        opt_bool(wait)?;
        if self.gpio_out(channel)?.pulse == 0.0 {
            return Err(op("GpioPulseNotSupported", "This GPIO channel does not support pulsing"));
        }
        Ok(())
    }

    // ------------------------------------------------------------------ HID

    /// Names outside kvmd's validator lists are 400; valid names the device doesn't offer are ignored.
    fn hid_set_params(&mut self, keyboard: Option<&str>, mouse: Option<&str>, jiggler: Option<&str>) -> Res {
        keyboard.map(|k| valid_in(Some(k), "keyboard output", KEYBOARD_OUTPUTS)).transpose()?;
        let mouse = mouse.map(|m| valid_in(Some(m), "mouse output", MOUSE_OUTPUTS)).transpose()?;
        let jiggler = opt_bool(jiggler)?;
        if let Some(m) = mouse.filter(|m| MOUSE_AVAILABLE.contains(m)) {
            self.mouse_absolute = m != "usb_rel";
        }
        if let Some(j) = jiggler {
            self.jiggler_active = j;
        }
        Ok(())
    }

    /// A no-op on HIDs that can't be connected or disconnected (OTG).
    fn hid_set_connected(&mut self, connected: Option<&str>) -> Res {
        let connected = valid_bool(connected)?;
        if let Some(c) = &mut self.hid_connected {
            *c = connected;
        }
        Ok(())
    }

    // ------------------------------------------------------------------ Streamer

    /// kvmd's `/streamer/set_params`: a parameter the streamer lacks is an error, then the validator's range,
    /// then the streamer's limits, outside which a value is silently ignored. Empty values are skipped.
    fn streamer_set_params<'q>(&mut self, get: &impl Fn(&str) -> Option<&'q str>) -> Res {
        let given = |k: &str| get(k).filter(|v| !v.is_empty());
        let mut resolution = None;
        if let Some(r) = given("resolution") {
            if self.resolutions.is_empty() {
                return Err(op("StreamerResolutionNotSupported", "This streamer does not support resolution settings"));
            }
            // One the streamer doesn't offer is silently ignored, like a value outside the limits.
            let r = valid_resolution(r)?;
            resolution = self.resolutions.iter().copied().find(|a| *a == r);
        }
        let mut changes = Vec::new();
        for (name, lo, hi, limits) in [
            ("quality", 1, 100, (1, 100)),
            ("desired_fps", 0, 120, (0, 70)),
            ("h264_bitrate", 25, 20000, (25, 20000)),
            ("h264_gop", 0, 60, (0, 60)),
        ] {
            let Some(v) = given(name) else { continue };
            if name.starts_with("h264") && !self.h264 {
                return Err(op("StreamerH264NotSupported", "This streamer does not support H264"));
            }
            let v = valid_int(v, name, lo, hi)?;
            if (limits.0..=limits.1).contains(&v) {
                changes.push((name, v));
            }
        }
        if let Some(r) = resolution {
            self.params.resolution = r;
        }
        for (name, v) in changes {
            let p = &mut self.params;
            *match name {
                "quality" => &mut p.quality,
                "desired_fps" => &mut p.desired_fps,
                "h264_bitrate" => &mut p.h264_bitrate,
                _ => &mut p.h264_gop,
            } = v;
        }
        Ok(())
    }

    // ------------------------------------------------------------------ State and events

    /// Every state event this device sends on connect, in order: hid, streamer, then gpio, atx and msd.
    pub(crate) fn events(&self) -> Vec<String> {
        let mut out = vec![self.hid_event(), self.streamer_event()];
        if self.device_events {
            out.extend([
                event("gpio", self.gpio_state()),
                event("atx", self.atx_state()),
                event("msd", self.msd_state()),
            ]);
        }
        // Last, so `with_device` can compare events by position. Independent of `device_events`.
        if self.keymaps {
            out.push(event("hid_keymaps", self.keymaps_state()));
        }
        out
    }

    fn keymaps_state(&self) -> Value {
        json!({"keymaps": {"default": KEYMAP_DEFAULT, "available": KEYMAPS}})
    }

    /// The body of `GET /api/hid/keymaps`; `None` (answered 404) on a device without layouts.
    pub(crate) fn keymaps_reply(&self) -> Option<Value> {
        self.keymaps.then(|| json!({"ok": true, "result": self.keymaps_state()}))
    }

    /// kvmd's check of print's `keymap`: the status and reply of a refusal. A device without layouts accepts
    /// anything, as an older kvmd would not know the parameter.
    pub(crate) fn check_keymap(&self, keymap: Option<&str>) -> Option<(u16, Value)> {
        let name = keymap?;
        if !self.keymaps || KEYMAPS.contains(&name) {
            return None;
        }
        let f =
            Fail { status: 400, error: "ValidatorError", msg: format!("The argument '{name}' is not a valid keymap") };
        Some((f.status, fail_json(&f)))
    }

    pub(crate) fn hid_event(&self) -> String {
        let active = if self.mouse_absolute { "usb" } else { "usb_rel" };
        event(
            "hid",
            json!({
                "enabled": true, "online": true, "busy": false, "connected": self.hid_connected,
                "keyboard": {"online": true, "leds": {"caps": false, "scroll": false, "num": false},
                             "outputs": {"available": [], "active": ""}},
                "mouse": {"online": true, "absolute": self.mouse_absolute,
                          "outputs": {"available": MOUSE_AVAILABLE, "active": active}},
                "jiggler": {"enabled": true, "active": self.jiggler_active, "interval": 60},
            }),
        )
    }

    pub(crate) fn streamer_event(&self) -> String {
        let mut limits = json!({"desired_fps": {"min": 0, "max": 70}});
        if self.h264 {
            limits["h264_bitrate"] = json!({"min": 25, "max": 20000});
            limits["h264_gop"] = json!({"min": 0, "max": 60});
        }
        if !self.resolutions.is_empty() {
            limits["available_resolutions"] = json!(self.resolutions);
        }
        event(
            "streamer",
            json!({
                "features": {"quality": true, "resolution": !self.resolutions.is_empty(), "h264": self.h264},
                "limits": limits,
                "params": self.streamer_params(),
                "streamer": {"source": {"online": self.source_online}},
            }),
        )
    }

    pub(crate) fn streamer_params(&self) -> Value {
        let p = &self.params;
        let mut v = json!({"quality": p.quality, "desired_fps": p.desired_fps});
        if !self.resolutions.is_empty() {
            v["resolution"] = json!(p.resolution);
        }
        if self.h264 {
            v["h264_bitrate"] = json!(p.h264_bitrate);
            v["h264_gop"] = json!(p.h264_gop);
        }
        v
    }

    fn atx_state(&self) -> Value {
        let a = &self.atx;
        json!({
            "enabled": a.enabled, "busy": a.busy,
            "acts": {"power": false, "reset": false},
            "leds": {"power": a.power, "hdd": a.hdd},
        })
    }

    fn msd_state(&self) -> Value {
        let Some(m) = &self.msd else {
            return json!({"enabled": false, "online": false, "busy": false, "storage": null, "drive": null});
        };
        let images: serde_json::Map<String, Value> = m.images.iter().map(|(n, i)| (n.clone(), i.json())).collect();
        json!({
            // kvmd reports busy for the whole of an upload.
            "enabled": true, "online": true, "busy": m.uploading.is_some(),
            "drive": m.drive_json(),
            "storage": {
                "images": images,
                "parts": {"": {"size": m.part_size, "free": m.free, "writable": true}},
                "downloading": null,
                "uploading": m.uploading.as_ref().map(|u| json!({"name": u.name, "size": u.size, "written": u.written})),
            },
        })
    }

    fn gpio_state(&self) -> Value {
        let configured = !self.gpio.is_empty();
        let outputs: serde_json::Map<String, Value> = self
            .gpio
            .iter()
            .map(|(ch, o)| {
                let pulse = json!({"delay": o.pulse, "min_delay": 0.1, "max_delay": 0.1});
                (ch.clone(), json!({"switch": o.switch, "pulse": pulse, "hw": {"driver": "__gpio__", "pin": o.pin}}))
            })
            .collect();
        let out_state: serde_json::Map<String, Value> = self
            .gpio
            .iter()
            .map(|(ch, o)| (ch.clone(), json!({"online": true, "state": o.state, "busy": false})))
            .collect();
        let (inputs, in_state, table) = if configured {
            (
                json!({"led1": {"hw": {"driver": "__gpio__", "pin": "5"}}}),
                json!({"led1": {"online": true, "state": false}}),
                json!([
                    [{"type": "label", "text": "Relay"},
                     {"type": "output", "channel": "relay1", "confirm": false, "hide": false, "text": "Click"}],
                    null,
                    [{"type": "input", "channel": "led1", "color": "green"}],
                    [{"type": "label", "text": "Button"},
                     {"type": "output", "channel": "button1", "confirm": true, "hide": true, "text": "Press"}],
                ]),
            )
        } else {
            (json!({}), json!({}), json!([]))
        };
        json!({
            "model": {
                "scheme": {"inputs": inputs, "outputs": outputs},
                "view": {"header": {"title": [{"type": "label", "text": "GPIO"}]}, "table": table},
            },
            "state": {"inputs": in_state, "outputs": out_state},
        })
    }

    // ------------------------------------------------------------------ Simulation and inspection

    pub(crate) fn set_msd_images(&mut self, images: &[(&str, u64)]) {
        let Some(msd) = &mut self.msd else { return };
        msd.images = images
            .iter()
            .map(|&(name, size)| {
                let writable = !name.to_lowercase().ends_with(".iso");
                (name.to_string(), Image { size, writable, removable: true, complete: true })
            })
            .collect();
        if msd.image.as_ref().is_some_and(|n| !msd.images.contains_key(n)) {
            (msd.image, msd.connected) = (None, false);
        }
    }

    pub(crate) fn set_atx_leds(&mut self, power: bool, hdd: bool) {
        (self.atx.power, self.atx.hdd) = (power, hdd);
    }

    pub(crate) fn set_atx_busy(&mut self, busy: bool) {
        self.atx.busy = busy;
    }

    pub(crate) fn atx_power_led(&self) -> bool {
        self.atx.power
    }

    /// The drive object of the `msd` state, or `Null` when MSD is disabled.
    pub(crate) fn msd_drive(&self) -> Value {
        self.msd.as_ref().map_or(Value::Null, Msd::drive_json)
    }

    /// The `msd` event with the current state.
    pub(crate) fn msd_event(&self) -> String {
        event("msd", self.msd_state())
    }

    pub(crate) fn uploads(&self) -> Vec<FakeUpload> {
        self.uploads.clone()
    }

    pub(crate) fn msd_images(&self) -> Vec<String> {
        self.msd.as_ref().map(|m| m.images.keys().cloned().collect()).unwrap_or_default()
    }

    pub(crate) fn gpio_output(&self, channel: &str) -> Option<bool> {
        self.gpio.get(channel).map(|o| o.state)
    }

    pub(crate) fn jiggler_active(&self) -> bool {
        self.jiggler_active
    }
}

fn fail_json(f: &Fail) -> Value {
    json!({"ok": false, "result": {"error": f.error, "error_msg": f.msg}})
}

fn event(event_type: &str, event: Value) -> String {
    json!({"event_type": event_type, "event": event}).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model() -> DeviceModel {
        DeviceModel::new(&FakeOptions::default())
    }

    #[test]
    fn validators_follow_kvmd() {
        assert!(valid_bool(Some("1")).unwrap());
        assert!(!valid_bool(Some("False")).unwrap());
        assert_eq!(valid_bool(Some("2")).unwrap_err().error, "ValidatorError");
        assert_eq!(valid_bool(None).unwrap_err().status, 400);
        assert!(valid_image_name(Some(".hidden")).is_err());
        assert!(valid_image_name(Some("a/b")).is_err());
        assert!(valid_image_name(Some("lost+found")).is_err());
        assert_eq!(valid_image_name(Some(" x\u{7}y.iso ")).unwrap(), "x_y.iso");
    }

    #[test]
    fn atx_power_actions_depend_on_the_led() {
        let mut m = model();
        assert_eq!(m.handle("/api/atx/power", "action=off").0, 200);
        assert!(!m.atx.power, "off leaves a dark LED alone");
        m.handle("/api/atx/power", "action=on");
        assert!(m.atx.power);
        m.handle("/api/atx/power", "action=reset_hard");
        assert!(m.atx.power, "reset does not touch power");
        m.handle("/api/atx/power", "action=off_hard");
        assert!(!m.atx.power);
        m.handle("/api/atx/click", "button=power");
        assert!(m.atx.power);
        // With the LED already lit, `on` clicks nothing, so a busy ATX is no obstacle.
        m.atx.busy = true;
        assert_eq!(m.handle("/api/atx/power", "action=on").0, 200);
        assert_eq!(m.handle("/api/atx/power", "action=off").0, 409);
    }

    #[test]
    fn msd_coercions() {
        let mut m = model();
        m.handle("/api/msd/set_params", "image=static.img&cdrom=0&rw=1");
        assert_eq!(m.msd_drive()["rw"], true);
        m.handle("/api/msd/set_params", "cdrom=1");
        assert_eq!((m.msd_drive()["cdrom"].clone(), m.msd_drive()["rw"].clone()), (json!(true), json!(false)));
        m.handle("/api/msd/set_params", "image=debian.iso&cdrom=0&rw=1");
        assert_eq!(m.msd_drive()["rw"], false, "debian.iso is read-only");
        m.msd
            .as_mut()
            .unwrap()
            .images
            .insert("huge.img".into(), Image { size: CDROM_MAX, writable: true, removable: true, complete: true });
        m.handle("/api/msd/set_params", "image=huge.img&cdrom=1");
        assert_eq!(m.msd_drive()["cdrom"], false, "too big for a CD-ROM");
        assert_eq!(m.handle("/api/msd/set_params", "image=").0, 200);
        assert_eq!(m.msd_drive()["image"], Value::Null);
    }

    #[test]
    fn msd_remove_frees_space() {
        let mut m = model();
        assert_eq!(m.handle("/api/msd/remove", "image=debian.iso").0, 200);
        assert_eq!(m.msd.as_ref().unwrap().free, 20_000_000_000 + 657_457_152);
        assert_eq!(m.handle("/api/msd/remove", "image=debian.iso").1["result"]["error"], "MsdUnknownImageError");
        assert_eq!(m.handle("/api/msd/remove", "").1["result"]["error"], "ValidatorError");
    }

    #[test]
    fn streamer_validation_order() {
        let mut m = model();
        assert_eq!(m.handle("/api/streamer/set_params", "desired_fps=121").0, 400);
        assert_eq!(m.handle("/api/streamer/set_params", "h264_gop=61").0, 400);
        assert_eq!(m.handle("/api/streamer/set_params", "quality=").0, 200, "empty values are skipped");
        // A refused request changes nothing.
        assert_eq!(m.handle("/api/streamer/set_params", "quality=50&h264_gop=x").0, 400);
        assert_eq!(m.streamer_params()["quality"], 80);
    }

    #[test]
    fn msd_is_busy_during_an_upload() {
        let mut m = model();
        let t = m.write_begin("image=new.img", Some("10")).ok().unwrap();
        assert_eq!(m.msd_state()["busy"], true);
        for (path, query) in [
            ("/api/msd/set_params", "image=static.img"),
            ("/api/msd/set_connected", "connected=1"),
            ("/api/msd/remove", "image=debian.iso"),
        ] {
            let (status, reply) = m.handle(path, query);
            assert_eq!((status, reply["result"]["error"].clone()), (409, json!("MsdIsBusyError")), "{path}");
        }
        m.msd_write_end(&t, 10, [0; 32]);
        assert_eq!(m.msd_state()["busy"], false);
        assert_eq!(m.handle("/api/msd/set_params", "image=static.img").0, 200);
    }

    #[test]
    fn uploaded_iso_is_not_writable() {
        let mut m = model();
        for (name, writable) in [("a.iso", false), ("B.ISO", false), ("c.img", true)] {
            let t = m.write_begin(&format!("image={name}"), Some("1")).ok().unwrap();
            m.msd_write_end(&t, 1, [0; 32]);
            assert_eq!(m.msd_state()["storage"]["images"][name]["writable"], writable, "{name}");
        }
    }

    #[test]
    fn streamer_resolution_option() {
        let mut m = model();
        assert_eq!(
            m.handle("/api/streamer/set_params", "resolution=640x480").1["result"]["error"],
            "StreamerResolutionNotSupported"
        );
        let mut m = DeviceModel::new(&FakeOptions { streamer_resolution: true, ..Default::default() });
        assert!(m.streamer_event().contains(r#""resolution":true"#));
        assert_eq!(m.streamer_params()["resolution"], "1280x720");
        assert_eq!(m.handle("/api/streamer/set_params", "resolution=640x480").0, 200);
        assert_eq!(m.streamer_params()["resolution"], "640x480");
        assert_eq!(m.handle("/api/streamer/set_params", "resolution=800x600").0, 200, "not offered: ignored");
        assert_eq!(m.streamer_params()["resolution"], "640x480");
        assert_eq!(m.handle("/api/streamer/set_params", "resolution=big").0, 400);
    }

    #[test]
    fn minimal_device_lacks_device_routes() {
        let m = DeviceModel::new(&FakeOptions { device_events: false, keymaps: false, ..Default::default() });
        assert!(!m.has_route("/api/msd/remove"));
        assert!(!m.has_route("/api/msd/reset"));
        assert!(m.has_route("/api/hid/reset"));
        assert!(m.has_route("/api/streamer/reset"));
        assert_eq!(m.events().len(), 2);
        let m = DeviceModel::new(&FakeOptions { device_events: false, ..Default::default() });
        assert_eq!(m.events().len(), 3, "hid_keymaps does not depend on device_events");
    }

    #[test]
    fn keymaps_route_and_event() {
        let m = model();
        assert_eq!(
            m.keymaps_reply().unwrap(),
            json!({"ok": true, "result": {"keymaps": {"default": "en-us", "available": ["de", "en-us", "fr"]}}})
        );
        let ev: Value = serde_json::from_str(m.events().last().unwrap()).unwrap();
        assert_eq!(ev["event_type"], "hid_keymaps");
        assert_eq!(ev["event"], json!({"keymaps": {"default": "en-us", "available": ["de", "en-us", "fr"]}}));
        assert!(m.check_keymap(None).is_none());
        assert!(m.check_keymap(Some("de")).is_none());
        let (status, body) = m.check_keymap(Some("xx")).unwrap();
        assert_eq!(status, 400);
        assert_eq!(body["result"]["error"], "ValidatorError");
        assert_eq!(body["result"]["error_msg"], "The argument 'xx' is not a valid keymap");

        let m = DeviceModel::new(&FakeOptions { keymaps: false, ..Default::default() });
        assert!(m.keymaps_reply().is_none());
        assert!(m.events().iter().all(|e| !e.contains("hid_keymaps")));
        assert!(m.check_keymap(Some("xx")).is_none());
    }

    #[test]
    fn msd_reset_disconnects_the_drive_and_is_busy_during_an_upload() {
        let mut m = model();
        assert_eq!(m.handle("/api/msd/set_params", "image=static.img&cdrom=0&rw=1").0, 200);
        assert_eq!(m.handle("/api/msd/set_connected", "connected=1").0, 200);
        let image = m.msd_drive()["image"].clone();
        assert_ne!(image, Value::Null);
        assert_eq!(m.handle("/api/msd/reset", "").0, 200);
        let drive = m.msd_drive();
        assert_eq!(drive["connected"], false);
        assert_eq!(drive["image"], image, "the selected image stays, as kvmd reports it");
        assert_eq!((drive["cdrom"].clone(), drive["rw"].clone()), (json!(false), json!(true)));
        assert_eq!(m.handle("/api/msd/set_connected", "connected=1").0, 200, "Connect works again");
        assert_eq!(m.handle("/api/msd/set_connected", "connected=0").0, 200);
        assert_eq!(m.handle("/api/streamer/reset", "").0, 200);

        let t = m.write_begin("image=new.img", Some("10")).ok().unwrap();
        let (status, reply) = m.handle("/api/msd/reset", "");
        assert_eq!((status, reply["result"]["error"].clone()), (409, json!("MsdIsBusyError")));
        m.msd_write_end(&t, 10, [0; 32]);

        let mut off = DeviceModel::new(&FakeOptions { msd: false, ..Default::default() });
        assert_eq!(off.handle("/api/msd/reset", "").1["result"]["error_msg"], "MSD is disabled");
    }
}
