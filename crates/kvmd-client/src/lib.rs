//! GTK-free client for the PiKVM kvmd API.

pub mod auth;
pub mod device;
pub mod error;
pub mod hid;
pub mod http;
pub mod input;
pub mod janus;
pub mod media;
pub mod mjpeg;
pub mod proto;
pub mod session;
pub mod stream;
pub mod timing;
pub mod tls;
pub mod ws;

pub use error::Error;
