//! GTK-free client for the PiKVM kvmd API.

pub mod auth;
pub mod error;
pub mod hid;
pub mod http;
pub mod proto;
pub mod tls;

pub use error::Error;
