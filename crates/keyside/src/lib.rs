/// The name people see, from [package.metadata.app] name.
pub const APP_NAME: &str = env!("KEYSIDE_APP_NAME");
/// The macOS bundle ID, from [package.metadata.app] macos-bundle-id.
pub const MACOS_BUNDLE_ID: &str = env!("KEYSIDE_MACOS_BUNDLE_ID");

pub mod audio;
mod backlog;
pub mod cli;
pub mod env;
pub mod macos_bundle;
pub mod mic_access;
pub mod profile_edit;
pub mod profiles;
pub mod runtime;
pub mod sdp_audio;
pub mod secrets;
pub mod sink;
pub mod ui;
pub mod video;
pub mod webrtc;
