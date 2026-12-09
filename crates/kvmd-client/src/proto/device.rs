//! Device state models (ATX, MSD, GPIO, streamer settings) merged from `/api/ws` events.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

fn bool_at(v: &Value, key: &str) -> Option<bool> {
    v.get(key).and_then(Value::as_bool)
}

fn u64_at(v: &Value, key: &str) -> Option<u64> {
    v.get(key).and_then(Value::as_u64)
}

fn f64_at(v: &Value, key: &str) -> Option<f64> {
    v.get(key).and_then(Value::as_f64)
}

fn str_at(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::to_owned)
}

// ---------------------------------------------------------------- ATX

/// ATX power board state.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AtxState {
    pub enabled: bool,
    pub busy: bool,
    pub power_led: bool,
    pub hdd_led: bool,
}

impl AtxState {
    /// Applies a full (has `enabled`) or partial `atx` event.
    pub fn apply(&mut self, ev: &Value) {
        if let Some(enabled) = bool_at(ev, "enabled") {
            *self = AtxState { enabled, ..Default::default() };
        }
        if let Some(v) = bool_at(ev, "busy") {
            self.busy = v;
        }
        if let Some(leds) = ev.get("leds").filter(|l| l.is_object()) {
            if let Some(v) = bool_at(leds, "power") {
                self.power_led = v;
            }
            if let Some(v) = bool_at(leds, "hdd") {
                self.hdd_led = v;
            }
        }
    }
}

// ---------------------------------------------------------------- MSD

/// A mass-storage image.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct MsdImage {
    pub name: String,
    pub size: u64,
    pub mod_ts: f64,
    pub writable: bool,
    pub cdromable: bool,
    pub removable: bool,
    pub complete: bool,
}

/// The virtual drive.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct MsdDrive {
    pub image: Option<MsdImage>,
    pub connected: bool,
    pub cdrom: bool,
    pub rw: bool,
}

/// A storage partition.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct MsdPart {
    pub size: u64,
    pub free: u64,
    pub writable: bool,
}

/// An upload or download in progress.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MsdTransfer {
    pub name: String,
    pub size: u64,
    pub done: u64,
}

impl MsdTransfer {
    fn parse(v: &Value) -> Option<MsdTransfer> {
        if !v.is_object() {
            return None;
        }
        Some(MsdTransfer {
            name: str_at(v, "name")?,
            size: u64_at(v, "size").unwrap_or(0),
            done: u64_at(v, "written").or_else(|| u64_at(v, "readed")).unwrap_or(0),
        })
    }
}

/// MSD storage contents.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MsdStorage {
    pub images: BTreeMap<String, MsdImage>,
    pub parts: BTreeMap<String, MsdPart>,
    pub uploading: Option<MsdTransfer>,
    pub downloading: Option<MsdTransfer>,
}

fn parse_images(v: &Value) -> Option<BTreeMap<String, MsdImage>> {
    let map = v.as_object()?;
    let mut out = BTreeMap::new();
    for (name, img) in map {
        let mut img: MsdImage = serde_json::from_value(img.clone()).ok()?;
        img.name = name.clone();
        out.insert(name.clone(), img);
    }
    Some(out)
}

fn parse_parts(v: &Value) -> Option<BTreeMap<String, MsdPart>> {
    let map = v.as_object()?;
    let mut out = BTreeMap::new();
    for (name, part) in map {
        out.insert(name.clone(), serde_json::from_value(part.clone()).ok()?);
    }
    Some(out)
}

/// `Some(None)` for an explicit null, `Some(Some(t))` for a transfer, `None` if malformed.
fn parse_transfer(v: &Value) -> Option<Option<MsdTransfer>> {
    if v.is_null() { Some(None) } else { MsdTransfer::parse(v).map(Some) }
}

impl MsdStorage {
    fn apply(&mut self, v: &Value) {
        let mut bad = false;
        if let Some(x) = v.get("images") {
            match parse_images(x) {
                Some(m) => self.images = m,
                None => bad = true,
            }
        }
        if let Some(x) = v.get("parts") {
            match parse_parts(x) {
                Some(m) => self.parts = m,
                None => bad = true,
            }
        }
        if let Some(x) = v.get("uploading") {
            match parse_transfer(x) {
                Some(t) => self.uploading = t,
                None => bad = true,
            }
        }
        if let Some(x) = v.get("downloading") {
            match parse_transfer(x) {
                Some(t) => self.downloading = t,
                None => bad = true,
            }
        }
        if bad {
            tracing::debug!("msd event: malformed storage field ignored");
        }
    }
}

/// Mass-storage state.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MsdState {
    pub enabled: bool,
    pub online: bool,
    pub busy: bool,
    pub drive: Option<MsdDrive>,
    pub storage: Option<MsdStorage>,
}

impl MsdState {
    /// Applies a full (has `enabled`) or partial `msd` event.
    pub fn apply(&mut self, ev: &Value) {
        let mut bad = false;
        if let Some(enabled) = bool_at(ev, "enabled") {
            *self = MsdState { enabled, ..Default::default() };
        }
        if let Some(v) = bool_at(ev, "online") {
            self.online = v;
        }
        if let Some(v) = bool_at(ev, "busy") {
            self.busy = v;
        }
        if let Some(d) = ev.get("drive") {
            if d.is_null() {
                self.drive = None;
            } else if let Ok(drive) = serde_json::from_value::<MsdDrive>(d.clone()) {
                self.drive = Some(drive);
            } else {
                bad = true;
            }
        }
        if let Some(s) = ev.get("storage") {
            if s.is_null() {
                self.storage = None;
            } else if s.is_object() {
                self.storage.get_or_insert_with(MsdStorage::default).apply(s);
            } else {
                bad = true;
            }
        }
        if bad {
            tracing::debug!("msd event: malformed field ignored");
        }
    }
}

// ---------------------------------------------------------------- GPIO

/// Input LED colour.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GpioColor {
    #[default]
    Green,
    Yellow,
    Red,
    Blue,
    Cyan,
    Magenta,
    Pink,
    White,
}

impl GpioColor {
    fn parse(s: &str) -> GpioColor {
        match s {
            "yellow" => GpioColor::Yellow,
            "red" => GpioColor::Red,
            "blue" => GpioColor::Blue,
            "cyan" => GpioColor::Cyan,
            "magenta" => GpioColor::Magenta,
            "pink" => GpioColor::Pink,
            "white" => GpioColor::White,
            _ => GpioColor::Green,
        }
    }
}

/// One cell of the GPIO view.
#[derive(Clone, Debug, PartialEq)]
pub enum GpioItem {
    Label(String),
    Input { channel: String, color: GpioColor },
    Output { channel: String, text: String, confirm: bool, hide: bool },
}

impl GpioItem {
    fn parse(v: &Value) -> Option<GpioItem> {
        match v.get("type")?.as_str()? {
            "label" => Some(GpioItem::Label(str_at(v, "text").unwrap_or_default())),
            "input" => Some(GpioItem::Input {
                channel: str_at(v, "channel")?,
                color: GpioColor::parse(v.get("color").and_then(Value::as_str).unwrap_or("")),
            }),
            "output" => Some(GpioItem::Output {
                channel: str_at(v, "channel")?,
                text: str_at(v, "text").unwrap_or_default(),
                confirm: bool_at(v, "confirm").unwrap_or(false),
                hide: bool_at(v, "hide").unwrap_or(false),
            }),
            _ => None,
        }
    }

    fn parse_list(v: &Value) -> Vec<GpioItem> {
        v.as_array().map(|a| a.iter().filter_map(GpioItem::parse).collect()).unwrap_or_default()
    }
}

/// Output capabilities.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GpioOutputScheme {
    pub switch: bool,
    pub pulse_delay: f64,
    pub min_delay: f64,
    pub max_delay: f64,
}

/// GPIO layout and capabilities.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GpioModel {
    pub inputs: BTreeSet<String>,
    pub outputs: BTreeMap<String, GpioOutputScheme>,
    pub title: Vec<GpioItem>,
    pub table: Vec<Option<Vec<GpioItem>>>,
}

impl GpioModel {
    fn parse(v: &Value) -> Option<GpioModel> {
        if !v.is_object() {
            return None;
        }
        let scheme = v.get("scheme");
        let inputs = scheme
            .and_then(|s| s.get("inputs"))
            .and_then(Value::as_object)
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default();
        let outputs = scheme
            .and_then(|s| s.get("outputs"))
            .and_then(Value::as_object)
            .map(|m| {
                m.iter()
                    .map(|(k, o)| {
                        let pulse = o.get("pulse").unwrap_or(&Value::Null);
                        let scheme = GpioOutputScheme {
                            switch: bool_at(o, "switch").unwrap_or(false),
                            pulse_delay: f64_at(pulse, "delay").unwrap_or(0.0),
                            min_delay: f64_at(pulse, "min_delay").unwrap_or(0.0),
                            max_delay: f64_at(pulse, "max_delay").unwrap_or(0.0),
                        };
                        (k.clone(), scheme)
                    })
                    .collect()
            })
            .unwrap_or_default();
        let view = v.get("view");
        let title = view.and_then(|w| w.pointer("/header/title")).map(GpioItem::parse_list).unwrap_or_default();
        let table = view
            .and_then(|w| w.get("table"))
            .and_then(Value::as_array)
            .map(|rows| rows.iter().map(|r| if r.is_array() { Some(GpioItem::parse_list(r)) } else { None }).collect())
            .unwrap_or_default();
        Some(GpioModel { inputs, outputs, title, table })
    }
}

/// Live state of one GPIO channel.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GpioChannel {
    pub online: bool,
    pub state: bool,
    pub busy: bool,
}

impl GpioChannel {
    fn parse(v: &Value) -> Option<GpioChannel> {
        if !v.is_object() {
            return None;
        }
        Some(GpioChannel {
            online: bool_at(v, "online").unwrap_or(false),
            state: bool_at(v, "state").unwrap_or(false),
            busy: bool_at(v, "busy").unwrap_or(false),
        })
    }
}

/// GPIO model plus per-channel state.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GpioState {
    pub model: GpioModel,
    pub inputs: BTreeMap<String, GpioChannel>,
    pub outputs: BTreeMap<String, GpioChannel>,
}

impl GpioState {
    /// Applies a full (has `model`) or partial `gpio` event.
    pub fn apply(&mut self, ev: &Value) {
        let mut bad = false;
        if let Some(m) = ev.get("model") {
            match GpioModel::parse(m) {
                Some(model) => *self = GpioState { model, ..Default::default() },
                None => bad = true,
            }
        }
        if let Some(state) = ev.get("state").filter(|s| s.is_object()) {
            for (key, target) in [("inputs", &mut self.inputs), ("outputs", &mut self.outputs)] {
                let Some(map) = state.get(key).and_then(Value::as_object) else { continue };
                for (ch, v) in map {
                    match GpioChannel::parse(v) {
                        Some(c) => {
                            target.insert(ch.clone(), c);
                        }
                        None => bad = true,
                    }
                }
            }
        }
        if bad {
            tracing::debug!("gpio event: malformed field ignored");
        }
    }
}

// ---------------------------------------------------------------- Streamer

/// An inclusive integer range.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Range {
    pub min: i64,
    pub max: i64,
}

/// Which parameters the streamer supports.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct StreamerFeatures {
    pub quality: bool,
    pub resolution: bool,
    pub h264: bool,
}

/// Allowed parameter ranges.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct StreamerLimits {
    pub desired_fps: Range,
    pub h264_bitrate: Option<Range>,
    pub h264_gop: Option<Range>,
    pub available_resolutions: Vec<String>,
}

/// Current streamer parameters.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct StreamerParams {
    pub quality: Option<u8>,
    pub desired_fps: Option<u32>,
    pub resolution: Option<String>,
    pub h264_bitrate: Option<u32>,
    pub h264_gop: Option<u32>,
}

/// Streamer features, limits and parameters.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StreamerSettings {
    pub features: StreamerFeatures,
    pub limits: StreamerLimits,
    pub params: StreamerParams,
}

impl StreamerSettings {
    /// Applies a full (has `features`) or partial `streamer` event.
    /// Returns whether anything held here changed.
    pub fn apply(&mut self, ev: &Value) -> bool {
        let before = self.clone();
        let mut bad = false;
        if let Some(f) = ev.get("features") {
            match serde_json::from_value::<StreamerFeatures>(f.clone()) {
                Ok(features) => *self = StreamerSettings { features, ..Default::default() },
                Err(_) => bad = true,
            }
        }
        if let Some(l) = ev.get("limits") {
            match serde_json::from_value(l.clone()) {
                Ok(limits) => self.limits = limits,
                Err(_) => bad = true,
            }
        }
        if let Some(p) = ev.get("params") {
            match serde_json::from_value(p.clone()) {
                Ok(params) => self.params = params,
                Err(_) => bad = true,
            }
        }
        if bad {
            tracing::debug!("streamer event: malformed field ignored");
        }
        *self != before
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn j(s: &str) -> Value {
        serde_json::from_str(s).unwrap()
    }

    #[test]
    fn atx_full_and_partial() {
        let mut a = AtxState::default();
        a.apply(&j(r#"{"enabled": true, "busy": false,
 "acts": {"power": false, "reset": false},
 "leds": {"power": true, "hdd": false}}"#));
        assert!(a.enabled && a.power_led && !a.hdd_led && !a.busy);
        a.apply(&j(r#"{"busy":true,"acts":{"power":true,"reset":false}}"#));
        assert!(a.busy && a.enabled && a.power_led);
        a.apply(&j(r#"{"enabled": false, "busy": false, "leds": {"power": false, "hdd": false}}"#));
        assert!(!a.enabled && !a.power_led);
    }

    const MSD_FULL: &str = r#"{"enabled": true, "online": true, "busy": false,
 "drive": {"image": {"name": "debian.iso", "size": 657457152, "mod_ts": 1.7e9, "writable": false,
                     "cdromable": true, "removable": true, "complete": true, "in_storage": true,
                     "url": null, "proto": "file"},
           "connected": false, "cdrom": true, "rw": false},
 "storage": {"images": {"debian.iso": {"size": 657457152, "mod_ts": 1.7e9, "writable": false,
                                       "cdromable": true, "removable": true, "complete": true}},
             "parts": {"": {"size": 30000000000, "free": 20000000000, "writable": true}},
             "downloading": null,
             "uploading": {"name": "new.iso", "size": 1000, "written": 500}}}"#;

    #[test]
    fn msd_full_parses_drive_and_storage() {
        let mut m = MsdState::default();
        m.apply(&j(MSD_FULL));
        assert!(m.enabled && m.online && !m.busy);
        let drive = m.drive.as_ref().unwrap();
        assert_eq!(drive.image.as_ref().unwrap().name, "debian.iso");
        assert!(drive.cdrom && !drive.connected);
        let st = m.storage.as_ref().unwrap();
        assert_eq!(st.images.len(), 1);
        assert_eq!(st.images["debian.iso"].name, "debian.iso");
        assert_eq!(st.images["debian.iso"].size, 657457152);
        assert_eq!(st.parts[""].free, 20000000000);
        assert_eq!(st.uploading, Some(MsdTransfer { name: "new.iso".into(), size: 1000, done: 500 }));
        assert_eq!(st.downloading, None);
    }

    #[test]
    fn msd_downloading_uses_readed() {
        let mut m = MsdState::default();
        m.apply(&j(r#"{"storage":{"downloading":{"name":"a.iso","size":10,"readed":4}}}"#));
        assert_eq!(m.storage.unwrap().downloading, Some(MsdTransfer { name: "a.iso".into(), size: 10, done: 4 }));
    }

    #[test]
    fn msd_images_diff_replaces_map() {
        let mut m = MsdState::default();
        m.apply(&j(MSD_FULL));
        m.apply(&json!({"storage":{"images":{"a.img":{"size":1},"c.img":{"size":3}}}}));
        assert_eq!(m.storage.as_ref().unwrap().images.len(), 2);
        m.apply(&json!({"storage":{"images":{"b.img":{"size":2,"removable":true}}}}));
        let st = m.storage.as_ref().unwrap();
        assert_eq!(st.images.keys().collect::<Vec<_>>(), vec!["b.img"]);
        assert_eq!(st.images["b.img"].name, "b.img");
        assert_eq!(st.parts[""].free, 20000000000);
        assert!(st.uploading.is_some());
    }

    #[test]
    fn msd_drive_null_and_offline() {
        let mut m = MsdState::default();
        m.apply(&j(MSD_FULL));
        m.apply(&j(r#"{"drive":null}"#));
        assert_eq!(m.drive, None);
        assert!(m.storage.is_some());
        m.apply(&j(MSD_FULL));
        m.apply(&j(r#"{"enabled": false, "online": false, "busy": false, "storage": null, "drive": null}"#));
        assert!(!m.enabled && !m.online);
        assert_eq!(m.storage, None);
        assert_eq!(m.drive, None);
    }

    #[test]
    fn msd_uploading_null_clears() {
        let mut m = MsdState::default();
        m.apply(&j(MSD_FULL));
        m.apply(&j(r#"{"storage":{"uploading":null}}"#));
        assert_eq!(m.storage.unwrap().uploading, None);
    }

    const GPIO_FULL: &str = r#"{"model": {"scheme": {"inputs":  {"led1":   {"hw": {"driver": "__gpio__", "pin": "5"}}},
                      "outputs": {"relay1": {"switch": true,  "pulse": {"delay": 0,   "min_delay": 0.1, "max_delay": 0.1}, "hw": {}},
                                  "button1":{"switch": false, "pulse": {"delay": 0.1, "min_delay": 0.1, "max_delay": 0.1}, "hw": {}}}},
           "view": {"header": {"title": [{"type": "label", "text": "GPIO"}]},
                    "table": [[{"type": "label", "text": "Relay"},
                               {"type": "output", "channel": "relay1", "confirm": false, "hide": false, "text": "Click"}],
                              null,
                              [{"type": "input", "channel": "led1", "color": "green"}]]}},
 "state": {"inputs":  {"led1":   {"online": true, "state": false}},
           "outputs": {"relay1": {"online": true, "state": false, "busy": false}}}}"#;

    #[test]
    fn gpio_full_parses_view() {
        let mut g = GpioState::default();
        g.apply(&j(GPIO_FULL));
        assert_eq!(g.model.title, vec![GpioItem::Label("GPIO".into())]);
        assert_eq!(g.model.table.len(), 3);
        assert_eq!(
            g.model.table[0],
            Some(vec![
                GpioItem::Label("Relay".into()),
                GpioItem::Output { channel: "relay1".into(), text: "Click".into(), confirm: false, hide: false }
            ])
        );
        assert_eq!(g.model.table[1], None);
        assert_eq!(g.model.table[2], Some(vec![GpioItem::Input { channel: "led1".into(), color: GpioColor::Green }]));
        assert_eq!(g.model.outputs["button1"].pulse_delay, 0.1);
        assert!(g.model.outputs["relay1"].switch);
        assert!(g.model.inputs.contains("led1"));
        assert!(g.inputs["led1"].online);
    }

    #[test]
    fn gpio_state_diff_is_per_channel() {
        let mut g = GpioState::default();
        g.apply(&j(GPIO_FULL));
        g.apply(&json!({"state":{"outputs":{"button1":{"online":true,"state":false,"busy":false}}}}));
        let before = g.outputs["button1"].clone();
        g.apply(&json!({"state":{"outputs":{"relay1":{"online":true,"state":true,"busy":false}}}}));
        assert!(g.outputs["relay1"].state);
        assert_eq!(g.outputs["button1"], before);
        assert!(g.inputs["led1"].online);
        assert_eq!(g.model.table.len(), 3);
    }

    #[test]
    fn gpio_unknown_color_and_type() {
        let mut g = GpioState::default();
        g.apply(&json!({"model":{"scheme":{},"view":{"table":[[
            {"type":"input","channel":"x","color":"orange"},
            {"type":"chart"}]]}}}));
        assert_eq!(g.model.table, vec![Some(vec![GpioItem::Input { channel: "x".into(), color: GpioColor::Green }])]);
    }

    const STREAMER_FULL: &str = r#"{"features": {"quality": true, "resolution": false, "h264": true},
 "limits": {"desired_fps": {"min": 0, "max": 70},
            "h264_bitrate": {"min": 25, "max": 20000}, "h264_gop": {"min": 0, "max": 60}},
 "params": {"quality": 80, "desired_fps": 40, "h264_bitrate": 5000, "h264_gop": 30},
 "applied": {"quality": 80},
 "streamer": {"source": {"online": true, "desired_fps": 40}},
 "snapshot": {"saved": null}}"#;

    #[test]
    fn streamer_settings_full_and_partial() {
        let mut s = StreamerSettings::default();
        assert!(s.apply(&j(STREAMER_FULL)));
        assert_eq!(s.params.quality, Some(80));
        assert_eq!(s.params.desired_fps, Some(40));
        assert_eq!(s.params.h264_bitrate, Some(5000));
        assert_eq!(s.params.h264_gop, Some(30));
        assert_eq!(s.limits.desired_fps, Range { min: 0, max: 70 });
        assert!(s.features.h264 && !s.features.resolution);
        assert!(s.apply(&json!({"params":{"quality":80,"desired_fps":30,"h264_bitrate":5000,"h264_gop":30}})));
        assert_eq!(s.params.desired_fps, Some(30));
        assert!(!s.apply(&json!({"streamer":{"source":{"online":true}}})));
    }

    #[test]
    fn streamer_without_h264_has_no_h264_limits() {
        let mut s = StreamerSettings::default();
        s.apply(&json!({"features":{"quality":true,"resolution":true,"h264":false},
            "limits":{"desired_fps":{"min":0,"max":70},"available_resolutions":["1280x720"]},
            "params":{"quality":50,"desired_fps":20,"resolution":"1280x720"}}));
        assert!(!s.features.h264);
        assert_eq!(s.limits.h264_bitrate, None);
        assert_eq!(s.params.h264_gop, None);
        assert_eq!(s.limits.available_resolutions, vec!["1280x720".to_string()]);
        assert_eq!(s.params.resolution.as_deref(), Some("1280x720"));
    }
}
