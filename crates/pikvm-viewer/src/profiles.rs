//! Connection profiles stored in `profiles.toml` (no secrets; passwords live in the keyring).

use std::io::Write;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use anyhow::{Context, Result, ensure};
use kvmd_client::hid::combo::{SavedMacro, SavedShortcut};
use kvmd_client::stream::StreamMode;
use kvmd_client::tls::{Endpoint, Fingerprint};
use serde::{Deserialize, Deserializer, Serialize};

/// Which side of the window the command bar sits on.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum BarPosition {
    #[default]
    Top,
    Bottom,
    Left,
    Right,
}

impl BarPosition {
    pub const ALL: [BarPosition; 4] = [BarPosition::Top, BarPosition::Bottom, BarPosition::Left, BarPosition::Right];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Top => "top",
            Self::Bottom => "bottom",
            Self::Left => "left",
            Self::Right => "right",
        }
    }

    /// Left and right bars stack their items top to bottom.
    pub fn is_vertical(self) -> bool {
        matches!(self, Self::Left | Self::Right)
    }
}

impl FromStr for BarPosition {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, String> {
        match s {
            "top" => Ok(Self::Top),
            "bottom" => Ok(Self::Bottom),
            "left" => Ok(Self::Left),
            "right" => Ok(Self::Right),
            other => Err(format!("unknown bar position {other:?}")),
        }
    }
}

/// An unknown position, or a value that isn't a string at all, loads as the default (top) instead of failing the
/// whole file.
fn lenient_bar_position<'de, D: Deserializer<'de>>(d: D) -> Result<BarPosition, D::Error> {
    Ok(match toml::Value::deserialize(d)? {
        toml::Value::String(s) => s.parse().unwrap_or_default(),
        _ => BarPosition::default(),
    })
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Profile {
    pub name: String,
    pub host: String,
    #[serde(default = "default_port")]
    pub port: u16,
    pub user: String,
    #[serde(default)]
    pub fingerprint: Option<String>,
    #[serde(default)]
    pub uses_2fa: bool,
    /// Swap Command and Control when forwarding keys.
    #[serde(default)]
    pub swap_cmd_ctrl: bool,
    /// Which video stream to use; `auto` tries Direct H.264, WebRTC H.264, then Legacy MJPEG.
    #[serde(default)]
    pub stream: StreamMode,
    /// Keep the command bar visible instead of auto-hiding it.
    #[serde(default)]
    pub bar_pinned: bool,
    /// Which side of the window the command bar sits on.
    #[serde(default, deserialize_with = "lenient_bar_position")]
    pub bar_position: BarPosition,
    /// Play the device's sound over WebRTC (System → Play sound). Off unless the user turns it on.
    #[serde(default)]
    pub play_audio: bool,
    /// kvmd keymap for Paste and Type text; `None` = the PiKVM's default.
    #[serde(default)]
    pub paste_keymap: Option<String>,
    /// User-saved key combinations.
    #[serde(default, rename = "shortcut")]
    pub shortcuts: Vec<SavedShortcut>,
    /// Recorded macros.
    #[serde(default, rename = "macro")]
    pub macros: Vec<SavedMacro>,
}

pub(crate) fn default_port() -> u16 {
    443
}

impl Profile {
    pub fn endpoint(&self) -> Endpoint {
        Endpoint::new(self.host.clone(), self.port)
    }

    pub fn pin(&self) -> Option<Fingerprint> {
        self.fingerprint.as_deref().and_then(|f| Fingerprint::from_hex(f).ok())
    }

    /// Keyring account for this profile's password: `{user}@{host lowercased}:{port}`.
    pub fn keyring_account(&self) -> String {
        format!("{}@{}:{}", self.user, self.host.to_lowercase(), self.port)
    }
}

#[derive(Serialize, Deserialize, Default)]
struct ProfilesFile {
    #[serde(default, rename = "profile")]
    profiles: Vec<Profile>,
}

pub struct ProfileStore {
    path: PathBuf,
}

impl ProfileStore {
    pub fn new(path: PathBuf) -> Self {
        ProfileStore { path }
    }

    /// `$PIKVM_VIEWER_CONFIG_DIR/profiles.toml` if set, otherwise `<user config dir>/pikvm-viewer/profiles.toml`.
    pub fn default_path() -> PathBuf {
        if let Some(dir) = std::env::var_os("PIKVM_VIEWER_CONFIG_DIR") {
            return PathBuf::from(dir).join("profiles.toml");
        }
        gtk::glib::user_config_dir().join("pikvm-viewer").join("profiles.toml")
    }

    fn load(&self) -> Result<ProfilesFile> {
        match std::fs::read_to_string(&self.path) {
            Ok(text) => toml::from_str(&text).with_context(|| format!("parsing {}", self.path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(ProfilesFile::default()),
            Err(e) => Err(e).with_context(|| format!("reading {}", self.path.display())),
        }
    }

    pub fn list(&self) -> Result<Vec<Profile>> {
        Ok(self.load()?.profiles)
    }

    pub fn get(&self, name: &str) -> Result<Option<Profile>> {
        Ok(self.list()?.into_iter().find(|p| p.name == name))
    }

    /// Inserts or replaces the profile with the same name. Writes atomically with mode 0600.
    pub fn upsert(&self, profile: &Profile) -> Result<()> {
        ensure!(!profile.name.trim().is_empty(), "profile name must not be empty");
        let mut file = self.load()?;
        match file.profiles.iter_mut().find(|p| p.name == profile.name) {
            Some(slot) => *slot = profile.clone(),
            None => file.profiles.push(profile.clone()),
        }
        self.save(&file)
    }

    fn save(&self, file: &ProfilesFile) -> Result<()> {
        let text = toml::to_string(file).context("serialising profiles")?;
        let dir = match self.path.parent() {
            Some(p) if !p.as_os_str().is_empty() => p,
            _ => Path::new("."),
        };
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        let file_name = self.path.file_name().context("profile path has no file name")?;
        let tmp = dir.join(format!(".{}.tmp", file_name.to_string_lossy()));
        let _ = std::fs::remove_file(&tmp);
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut out = opts.open(&tmp).with_context(|| format!("creating {}", tmp.display()))?;
        out.write_all(text.as_bytes())?;
        out.sync_all()?;
        drop(out);
        std::fs::rename(&tmp, &self.path).with_context(|| format!("replacing {}", self.path.display()))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(name: &str) -> Profile {
        Profile {
            name: name.into(),
            host: "kvm.example".into(),
            port: 443,
            user: "admin".into(),
            fingerprint: None,
            uses_2fa: false,
            swap_cmd_ctrl: false,
            stream: StreamMode::Auto,
            bar_pinned: false,
            bar_position: BarPosition::Top,
            shortcuts: vec![],
            macros: vec![],
            play_audio: false,
            paste_keymap: None,
        }
    }

    #[test]
    fn bar_position_round_trips_and_defaults() {
        let base = "[[profile]]\nname = \"a\"\nhost = \"h\"\nuser = \"u\"\n";
        let f: ProfilesFile = toml::from_str(base).unwrap();
        assert_eq!(f.profiles[0].bar_position, BarPosition::Top);
        let f: ProfilesFile = toml::from_str(&format!("{base}bar_position = \"left\"\n")).unwrap();
        assert_eq!(f.profiles[0].bar_position, BarPosition::Left);
        let f: ProfilesFile = toml::from_str(&format!("{base}bar_position = \"diagonal\"\n")).unwrap();
        assert_eq!(f.profiles[0].bar_position, BarPosition::Top);
        for odd in ["5", "true", "[\"left\"]", "{ side = \"left\" }"] {
            let f: ProfilesFile = toml::from_str(&format!("{base}bar_position = {odd}\n")).unwrap();
            assert_eq!(f.profiles[0].bar_position, BarPosition::Top, "{odd}");
        }
        let mut q = p("a");
        q.bar_position = BarPosition::Right;
        let s = toml::to_string(&ProfilesFile { profiles: vec![q] }).unwrap();
        assert!(s.contains("bar_position = \"right\""), "{s}");
        let back: ProfilesFile = toml::from_str(&s).unwrap();
        assert_eq!(back.profiles[0].bar_position, BarPosition::Right);
        assert!(BarPosition::Left.is_vertical() && BarPosition::Right.is_vertical());
        assert!(!BarPosition::Top.is_vertical() && !BarPosition::Bottom.is_vertical());
        assert_eq!("bottom".parse::<BarPosition>(), Ok(BarPosition::Bottom));
        assert_eq!(BarPosition::Bottom.as_str(), "bottom");
    }

    #[test]
    fn old_profile_defaults_to_auto() {
        let f: ProfilesFile = toml::from_str("[[profile]]\nname = \"a\"\nhost = \"h\"\nuser = \"u\"\n").unwrap();
        assert_eq!(f.profiles[0].stream, StreamMode::Auto);
        let mut q = p("a");
        q.stream = StreamMode::WebRtc;
        let s = toml::to_string(&ProfilesFile { profiles: vec![q] }).unwrap();
        assert!(s.contains("stream = \"webrtc\""), "{s}");
        let back: ProfilesFile = toml::from_str(&s).unwrap();
        assert_eq!(back.profiles[0].stream, StreamMode::WebRtc);
    }

    #[test]
    fn old_profile_without_swap_loads() {
        let f: ProfilesFile = toml::from_str("[[profile]]\nname = \"a\"\nhost = \"h\"\nuser = \"u\"\n").unwrap();
        assert!(!f.profiles[0].swap_cmd_ctrl);
        let mut q = p("a");
        q.swap_cmd_ctrl = true;
        let s = toml::to_string(&ProfilesFile { profiles: vec![q] }).unwrap();
        let back: ProfilesFile = toml::from_str(&s).unwrap();
        assert!(back.profiles[0].swap_cmd_ctrl);
    }

    #[test]
    fn old_profile_without_bar_fields_loads() {
        let f: ProfilesFile = toml::from_str("[[profile]]\nname = \"a\"\nhost = \"h\"\nuser = \"u\"\n").unwrap();
        assert!(!f.profiles[0].bar_pinned);
        assert!(f.profiles[0].shortcuts.is_empty());
        assert!(f.profiles[0].macros.is_empty());
    }

    #[test]
    fn profile_bar_fields_round_trip() {
        use kvmd_client::hid::combo::MacroStep;
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("p.toml");
        let s = ProfileStore::new(path.clone());
        let mut q = p("work");
        q.bar_pinned = true;
        q.shortcuts = vec![SavedShortcut { name: "Copy".into(), keys: vec!["ControlLeft".into(), "KeyC".into()] }];
        q.macros = vec![SavedMacro {
            name: "Hi".into(),
            steps: vec![
                MacroStep { code: "KeyH".into(), pressed: true, delay_ms: 10 },
                MacroStep { code: "KeyH".into(), pressed: false, delay_ms: 80 },
            ],
        }];
        s.upsert(&q).unwrap();
        assert_eq!(s.get("work").unwrap(), Some(q));
        let text = std::fs::read_to_string(path).unwrap();
        assert!(text.contains("[[profile.shortcut]]"), "{text}");
        assert!(text.contains("[[profile.macro]]"), "{text}");
    }

    #[test]
    fn play_audio_defaults_off_and_round_trips() {
        let f: ProfilesFile = toml::from_str("[[profile]]\nname = \"a\"\nhost = \"h\"\nuser = \"u\"\n").unwrap();
        assert!(!f.profiles[0].play_audio);
        let d = tempfile::tempdir().unwrap();
        let s = ProfileStore::new(d.path().join("p.toml"));
        let mut q = p("work");
        q.play_audio = true;
        // A saved shortcut is a TOML table after the plain keys: the flag must still save and load with it.
        q.shortcuts = vec![SavedShortcut { name: "Copy".into(), keys: vec!["ControlLeft".into(), "KeyC".into()] }];
        s.upsert(&q).unwrap();
        assert_eq!(s.get("work").unwrap(), Some(q));
    }

    #[test]
    fn old_profile_without_paste_keymap_loads() {
        let f: ProfilesFile = toml::from_str("[[profile]]\nname = \"a\"\nhost = \"h\"\nuser = \"u\"\n").unwrap();
        assert_eq!(f.profiles[0].paste_keymap, None);
    }

    #[test]
    fn paste_keymap_round_trips() {
        let d = tempfile::tempdir().unwrap();
        let s = ProfileStore::new(d.path().join("p.toml"));
        let mut q = p("work");
        q.paste_keymap = Some("de".into());
        // Saved shortcuts are tables after the plain keys: the layout must still save and load with them.
        q.shortcuts = vec![SavedShortcut { name: "Copy".into(), keys: vec!["ControlLeft".into(), "KeyC".into()] }];
        s.upsert(&q).unwrap();
        assert_eq!(s.get("work").unwrap(), Some(q));
    }

    #[test]
    fn profile_with_unknown_code_loads() {
        let f: ProfilesFile = toml::from_str(
            "[[profile]]\nname = \"a\"\nhost = \"h\"\nuser = \"u\"\n[[profile.shortcut]]\nname = \"b\"\nkeys = [\"Bogus\"]\n",
        )
        .unwrap();
        assert_eq!(f.profiles[0].shortcuts[0].resolve(), None);
    }

    #[test]
    fn saved_entries_with_missing_fields_load_disabled_and_save() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("p.toml");
        let text = "[[profile]]\nname = \"a\"\nhost = \"h\"\nuser = \"u\"\n\
            [[profile.shortcut]]\nname = \"No keys\"\n\
            [[profile.shortcut]]\nname = \"Copy\"\nkeys = [\"ControlLeft\", \"KeyC\"]\n\
            [[profile.shortcut]]\nkeys = [\"KeyA\"]\n\
            [[profile.macro]]\nname = \"No steps\"\n\
            [[profile.macro]]\nname = \"No pressed\"\n[[profile.macro.steps]]\ncode = \"KeyA\"\ndelay_ms = 5\n\
            [[profile.macro]]\nname = \"No code\"\n[[profile.macro.steps]]\npressed = true\ndelay_ms = 5\n\
            [[profile.macro]]\nname = \"No delay\"\n[[profile.macro.steps]]\ncode = \"KeyA\"\npressed = true\n\
            [[profile.macro.steps]]\ncode = \"KeyA\"\npressed = false\n\
            [[profile.macro]]\nname = \"Hi\"\n[[profile.macro.steps]]\ncode = \"KeyH\"\npressed = true\ndelay_ms = 0\n\
            [[profile.macro.steps]]\ncode = \"KeyH\"\npressed = false\ndelay_ms = 30\n\
            [[profile]]\nname = \"b\"\nhost = \"h2\"\nuser = \"u\"\n";
        std::fs::write(&path, text).unwrap();
        let s = ProfileStore::new(path);
        let list = s.list().unwrap();
        assert_eq!(list.len(), 2, "every profile still loads");
        let a = &list[0];
        // The broken entries load disabled; the good ones still work.
        assert_eq!(a.shortcuts[0].resolve(), None);
        assert_eq!(a.shortcuts[1].resolve(), Some(vec!["ControlLeft", "KeyC"]));
        assert_eq!(a.shortcuts[2].name, "");
        assert_eq!(a.shortcuts[2].resolve(), Some(vec!["KeyA"]));
        assert!(a.macros[0].schedule().is_none());
        assert!(a.macros[1].schedule().is_none(), "a step without `pressed` disables its macro");
        assert!(a.macros[2].schedule().is_none());
        assert_eq!(a.macros[3].schedule().map(|s| s.len()), Some(2), "a missing delay is the shortest gap");
        assert_eq!(a.macros[4].schedule().map(|s| s.len()), Some(2));
        // Saving still works, and the saved file loads again with the same entries.
        let mut b = list[1].clone();
        b.port = 8443;
        s.upsert(&b).unwrap();
        let again = s.list().unwrap();
        assert_eq!(again[0], list[0]);
        assert_eq!(again[1], b);
        assert!(again[0].macros[1].schedule().is_none(), "still disabled after a save");
    }

    #[test]
    fn missing_file_lists_empty() {
        let d = tempfile::tempdir().unwrap();
        assert!(ProfileStore::new(d.path().join("p.toml")).list().unwrap().is_empty());
    }

    #[test]
    fn upsert_get_and_replace() {
        let d = tempfile::tempdir().unwrap();
        let s = ProfileStore::new(d.path().join("sub/p.toml"));
        s.upsert(&p("work")).unwrap();
        let mut changed = p("work");
        changed.port = 8443;
        s.upsert(&changed).unwrap();
        assert_eq!(s.list().unwrap(), vec![changed.clone()]);
        assert_eq!(s.get("work").unwrap(), Some(changed));
        let text = std::fs::read_to_string(d.path().join("sub/p.toml")).unwrap();
        assert!(text.contains("[[profile]]") && text.contains("name = \"work\""));
    }

    #[cfg(unix)]
    #[test]
    fn file_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("p.toml");
        ProfileStore::new(path.clone()).upsert(&p("work")).unwrap();
        assert_eq!(std::fs::metadata(path).unwrap().permissions().mode() & 0o777, 0o600);
    }

    #[test]
    fn rejects_empty_name() {
        let d = tempfile::tempdir().unwrap();
        assert!(ProfileStore::new(d.path().join("p.toml")).upsert(&p("")).is_err());
    }

    #[test]
    fn keyring_account_format() {
        let mut x = p("w");
        x.user = "Admin".into();
        x.host = "KVM.Example".into();
        assert_eq!(x.keyring_account(), "Admin@kvm.example:443");
    }

    #[test]
    fn config_dir_override() {
        // SAFETY: no other test in this binary reads PIKVM_VIEWER_CONFIG_DIR concurrently.
        unsafe { std::env::set_var("PIKVM_VIEWER_CONFIG_DIR", "/tmp/pv-test") };
        assert_eq!(ProfileStore::default_path(), std::path::PathBuf::from("/tmp/pv-test/profiles.toml"));
    }
}
