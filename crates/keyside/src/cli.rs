//! Command-line interface: `--profile NAME`, `--add NAME ...`, `--list`, or no arguments (choose a profile).

use clap::{ArgGroup, Parser};
use kvmd_client::stream::StreamMode;
use kvmd_client::tls::Fingerprint;

use crate::profiles::{Profile, default_port};

#[derive(Debug, PartialEq)]
pub enum Command {
    /// `stream` overrides the profile's stream mode for this run only.
    Open {
        name: String,
        password_stdin: bool,
        stream: Option<StreamMode>,
    },
    Add {
        profile: Profile,
        password_stdin: bool,
    },
    List,
    /// Started with no arguments: open the only profile, or let the user choose (spec §5.6).
    Choose,
}

/// What a no-argument start does, given the saved profiles.
#[derive(Debug, PartialEq)]
pub enum Launch {
    Open(Profile),
    Choose(Vec<Profile>),
    NoProfiles,
}

/// 0 profiles: `NoProfiles`; 1: `Open` it; more: `Choose` among them in the given order.
pub fn launch_for(mut profiles: Vec<Profile>) -> Launch {
    match profiles.len() {
        0 => Launch::NoProfiles,
        1 => Launch::Open(profiles.remove(0)),
        _ => Launch::Choose(profiles),
    }
}

#[derive(Parser)]
#[command(
    name = "keyside",
    about = "Desktop client for PiKVM",
    group(ArgGroup::new("action").required(true).args(["profile", "add", "list"]))
)]
struct Cli {
    /// Open the saved profile with this name.
    #[arg(long, value_name = "NAME")]
    profile: Option<String>,
    /// Create or replace the profile with this name.
    #[arg(long, value_name = "NAME")]
    add: Option<String>,
    /// List saved profiles.
    #[arg(long)]
    list: bool,
    /// PiKVM host name or address (required with --add).
    #[arg(long, requires = "add", required_unless_present_any = ["profile", "list"])]
    host: Option<String>,
    /// PiKVM user name (required with --add).
    #[arg(long, requires = "add", required_unless_present_any = ["profile", "list"])]
    user: Option<String>,
    /// HTTPS port (default 443).
    #[arg(long, requires = "add", value_name = "PORT")]
    port: Option<u16>,
    /// Pinned leaf certificate SHA-256, 64 hex digits, optionally colon-separated.
    #[arg(long, requires = "add", value_parser = parse_fingerprint)]
    fingerprint: Option<String>,
    /// Swap Command and Control when forwarding keys (with --add).
    #[arg(long, requires = "add")]
    swap_cmd_ctrl: bool,
    /// Video stream: auto, direct, webrtc or mjpeg. With --add it is saved; with --profile it applies to this run only.
    #[arg(long, value_name = "MODE", value_parser = parse_stream, conflicts_with = "list")]
    stream: Option<StreamMode>,
    /// Read the password from stdin instead of prompting.
    #[arg(long, conflicts_with = "list")]
    password_stdin: bool,
}

fn parse_fingerprint(s: &str) -> Result<String, String> {
    Fingerprint::from_hex(s).map(|f| f.to_hex()).map_err(|e| e.to_string())
}

fn parse_stream(s: &str) -> Result<StreamMode, String> {
    s.parse().map_err(|_| format!("unknown stream mode {s:?}; use one of: auto, direct, webrtc, mjpeg"))
}

/// macOS LaunchServices can pass a `-psn_<n>_<n>` process serial number to an app opened from Finder.
fn is_process_serial(arg: &str) -> bool {
    arg.starts_with("-psn_")
}

pub fn parse_args<I: IntoIterator<Item = String>>(args: I) -> Result<Command, String> {
    let mut args = args.into_iter();
    let args: Vec<String> = args.next().into_iter().chain(args.filter(|a| !is_process_serial(a))).collect();
    if args.len() == 1 {
        return Ok(Command::Choose);
    }
    let cli = Cli::try_parse_from(args).map_err(|e| e.to_string())?;
    if cli.list {
        return Ok(Command::List);
    }
    if let Some(name) = cli.add {
        let profile = Profile {
            name,
            host: cli.host.ok_or("--host is required with --add")?,
            port: cli.port.unwrap_or_else(default_port),
            user: cli.user.ok_or("--user is required with --add")?,
            fingerprint: cli.fingerprint,
            uses_2fa: false,
            swap_cmd_ctrl: cli.swap_cmd_ctrl,
            stream: cli.stream.unwrap_or_default(),
            bar_pinned: false,
            bar_position: Default::default(),
            shortcuts: vec![],
            macros: vec![],
            play_audio: false,
            touchpad: false,
            paste_keymap: None,
        };
        return Ok(Command::Add { profile, password_stdin: cli.password_stdin });
    }
    if cli.swap_cmd_ctrl {
        // clap's `requires` ignores a defaulted bool flag, so enforce it here.
        return Err("--swap-cmd-ctrl requires --add".into());
    }
    let name = cli.profile.ok_or("one of --profile, --add or --list is required")?;
    Ok(Command::Open { name, password_stdin: cli.password_stdin, stream: cli.stream })
}

/// User-facing copy for an unknown profile name (spec §6).
pub fn unknown_profile_message(name: &str, known: &[Profile]) -> String {
    let names = if known.is_empty() {
        "(none)".to_string()
    } else {
        known.iter().map(|p| p.name.as_str()).collect::<Vec<_>>().join(", ")
    };
    format!("No profile named '{name}'. Known profiles: {names}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(a: &[&str]) -> Vec<String> {
        std::iter::once("keyside").chain(a.iter().copied()).map(String::from).collect()
    }

    #[test]
    fn parses_commands() {
        assert_eq!(
            parse_args(args(&["--profile", "work"])),
            Ok(Command::Open { name: "work".into(), password_stdin: false, stream: None })
        );
        assert_eq!(parse_args(args(&["--list"])), Ok(Command::List));
        let fp = "AB:".repeat(31) + "AB";
        assert_eq!(
            parse_args(args(&[
                "--add",
                "work",
                "--host",
                "kvm.example",
                "--user",
                "admin",
                "--port",
                "8443",
                "--fingerprint",
                &fp,
                "--password-stdin"
            ])),
            Ok(Command::Add {
                profile: Profile {
                    name: "work".into(),
                    host: "kvm.example".into(),
                    port: 8443,
                    user: "admin".into(),
                    fingerprint: Some("ab".repeat(32)),
                    uses_2fa: false,
                    swap_cmd_ctrl: false,
                    stream: StreamMode::Auto,
                    bar_pinned: false,
                    bar_position: Default::default(),
                    shortcuts: vec![],
                    macros: vec![],
                    play_audio: false,
                    touchpad: false,
                    paste_keymap: None,
                },
                password_stdin: true
            })
        );
    }

    #[test]
    fn add_with_swap() {
        let base = ["--add", "w", "--host", "kvm.example", "--user", "u"];
        let swap = |extra: &[&str]| match parse_args(args(&[&base[..], extra].concat())) {
            Ok(Command::Add { profile, .. }) => profile.swap_cmd_ctrl,
            other => panic!("{other:?}"),
        };
        assert!(swap(&["--swap-cmd-ctrl"]));
        assert!(!swap(&[]));
        assert!(parse_args(args(&["--profile", "a", "--swap-cmd-ctrl"])).unwrap_err().contains("--add"));
    }

    #[test]
    fn add_with_stream() {
        let base = ["--add", "w", "--host", "kvm.example", "--user", "u"];
        let stream = |extra: &[&str]| match parse_args(args(&[&base[..], extra].concat())) {
            Ok(Command::Add { profile, .. }) => profile.stream,
            other => panic!("{other:?}"),
        };
        assert_eq!(stream(&["--stream", "mjpeg"]), StreamMode::Mjpeg);
        assert_eq!(stream(&["--stream", "webrtc"]), StreamMode::WebRtc);
        assert_eq!(stream(&[]), StreamMode::Auto);
    }

    #[test]
    fn profile_stream_override_not_saved() {
        assert_eq!(
            parse_args(args(&["--profile", "work", "--stream", "direct"])),
            Ok(Command::Open { name: "work".into(), password_stdin: false, stream: Some(StreamMode::Direct) })
        );
        assert_eq!(
            parse_args(args(&["--profile", "work"])),
            Ok(Command::Open { name: "work".into(), password_stdin: false, stream: None })
        );
        assert!(parse_args(args(&["--list", "--stream", "direct"])).is_err());
    }

    #[test]
    fn bad_stream_value_rejected() {
        let e = parse_args(args(&["--profile", "work", "--stream", "udp"])).unwrap_err();
        for v in ["auto", "direct", "webrtc", "mjpeg"] {
            assert!(e.contains(v), "{e}");
        }
    }

    #[test]
    fn rejects_bad_invocations() {
        assert!(parse_args(args(&["--add", "work", "--host", "kvm.example"])).is_err()); // no --user
        assert!(parse_args(args(&["--add", "w", "--host", "h", "--user", "u", "--fingerprint", "zz"])).is_err());
        assert!(parse_args(args(&["--profile", "a", "--list"])).is_err());
    }

    fn test_profile(name: &str) -> Profile {
        Profile {
            name: name.into(),
            host: "127.0.0.1".into(),
            port: 443,
            user: "admin".into(),
            fingerprint: None,
            uses_2fa: false,
            swap_cmd_ctrl: false,
            stream: StreamMode::Auto,
            bar_pinned: false,
            bar_position: Default::default(),
            shortcuts: vec![],
            macros: vec![],
            play_audio: false,
            touchpad: false,
            paste_keymap: None,
        }
    }

    #[test]
    fn no_arguments_choose() {
        assert_eq!(parse_args(["keyside".to_string()]), Ok(Command::Choose));
        assert_eq!(parse_args(args(&["--list"])), Ok(Command::List));
        assert!(parse_args(args(&["--host", "h"])).is_err());
    }

    #[test]
    fn finder_process_serial_argument_is_ignored() {
        assert_eq!(parse_args(args(&["-psn_0_12345"])), Ok(Command::Choose));
        assert_eq!(parse_args(args(&["-psn_0_12345", "--list"])), Ok(Command::List));
        assert_eq!(
            parse_args(args(&["--profile", "work", "-psn_0_1"])),
            Ok(Command::Open { name: "work".into(), password_stdin: false, stream: None })
        );
        // Only a leading `-psn_` is dropped; a profile name that merely contains it is kept.
        assert_eq!(
            parse_args(args(&["--profile", "x-psn_1"])),
            Ok(Command::Open { name: "x-psn_1".into(), password_stdin: false, stream: None })
        );
    }

    #[test]
    fn launch_for_one_profile_opens_it() {
        assert_eq!(launch_for(vec![test_profile("a")]), Launch::Open(test_profile("a")));
    }

    #[test]
    fn launch_for_several_profiles_lists_them_in_order() {
        assert_eq!(
            launch_for(vec![test_profile("b"), test_profile("a")]),
            Launch::Choose(vec![test_profile("b"), test_profile("a")])
        );
    }

    #[test]
    fn launch_for_none_says_so() {
        assert_eq!(launch_for(vec![]), Launch::NoProfiles);
    }

    #[test]
    fn unknown_profile_copy() {
        let known = [Profile {
            name: "a".into(),
            host: "kvm.example".into(),
            port: 443,
            user: "u".into(),
            fingerprint: None,
            uses_2fa: false,
            swap_cmd_ctrl: false,
            stream: StreamMode::Auto,
            bar_pinned: false,
            bar_position: Default::default(),
            shortcuts: vec![],
            macros: vec![],
            play_audio: false,
            touchpad: false,
            paste_keymap: None,
        }];
        assert_eq!(unknown_profile_message("x", &known), "No profile named 'x'. Known profiles: a");
        assert_eq!(unknown_profile_message("x", &[]), "No profile named 'x'. Known profiles: (none)");
    }
}
