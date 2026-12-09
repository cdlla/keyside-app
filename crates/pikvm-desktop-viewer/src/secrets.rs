//! Password storage. The real store is the platform keyring; tests use `MemoryStore`.
//!
//! A sandboxed macOS build (the Mac App Store one) uses the data protection keychain, in the app's own access group.
//! It never sees the login-keychain items of other builds, so a user moving to it logs in once.

use std::collections::HashMap;
use std::sync::Mutex;

use anyhow::{Result, anyhow};
use tracing::{info, warn};

pub trait SecretStore: Send + Sync {
    fn get(&self, account: &str) -> Result<Option<String>>;
    fn set(&self, account: &str, secret: &str) -> Result<()>;
    fn delete(&self, account: &str) -> Result<()>;
}

const SERVICE: &str = "pikvm-desktop-viewer";
/// The keyring service before the project was renamed from pikvm-viewer. Passwords saved under it are still read
/// (and copied to [`SERVICE`]) for one release; drop it after that.
const LEGACY_SERVICE: &str = "pikvm-viewer";

/// Which credential store holds the passwords.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Keychain {
    /// keyring's default: the login keychain on macOS, Secret Service on Linux, Credential Manager on Windows.
    Default,
    /// The data protection keychain, in the app's own access group (sandboxed macOS app; TN3137).
    DataProtection,
}

/// `DataProtection` only for a sandboxed macOS process.
pub fn keychain_for(macos: bool, sandboxed: bool) -> Keychain {
    if macos && sandboxed { Keychain::DataProtection } else { Keychain::Default }
}

/// The pre-rename service is searched only in the default store (the data protection store never held it).
pub fn legacy_service_for(k: Keychain) -> Option<&'static str> {
    match k {
        Keychain::Default => Some(LEGACY_SERVICE),
        Keychain::DataProtection => None,
    }
}

/// The platform credential store (macOS Keychain, Secret Service, Windows Credential Manager).
///
/// In the default store, reads fall back to the service name from before the rename; see [`get_with_legacy`].
#[derive(Debug)]
pub struct KeyringStore {
    current: ServiceStore,
    legacy: Option<ServiceStore>,
}

impl KeyringStore {
    /// Selects the store for this process: the data protection keychain when sandboxed on macOS, keyring's default
    /// otherwise. Touches the real keychain, so tests never call it.
    pub fn new() -> Result<KeyringStore> {
        KeyringStore::for_keychain(keychain_for(cfg!(target_os = "macos"), crate::macos_bundle::is_sandboxed()))
    }

    /// Selects store `k`. keyring 4 (`v1` feature) installs its default store lazily on the first use;
    /// `store_status()` forces that installation and reports whether it succeeded. For `DataProtection` the data
    /// protection keychain then replaces it, before any entry is created. Touches the real keychain, so tests never
    /// call it.
    pub fn for_keychain(k: Keychain) -> Result<KeyringStore> {
        keyring::Entry::store_status().as_ref().map_err(|e| anyhow!("no keyring available: {e}"))?;
        if k == Keychain::DataProtection {
            use_data_protection_keychain()?;
        }
        Ok(KeyringStore { current: ServiceStore(SERVICE), legacy: legacy_service_for(k).map(ServiceStore) })
    }
}

/// Makes the data protection keychain keyring's default store.
#[cfg(target_os = "macos")]
fn use_data_protection_keychain() -> Result<()> {
    let store =
        apple_native_keyring_store::protected::Store::new().map_err(|e| anyhow!("no data protection keychain: {e}"))?;
    keyring_core::set_default_store(store);
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn use_data_protection_keychain() -> Result<()> {
    Err(anyhow!("the data protection keychain is macOS only"))
}

impl SecretStore for KeyringStore {
    fn get(&self, account: &str) -> Result<Option<String>> {
        match &self.legacy {
            Some(legacy) => get_with_legacy(&self.current, legacy, account),
            None => self.current.get(account),
        }
    }

    fn set(&self, account: &str, secret: &str) -> Result<()> {
        self.current.set(account, secret)
    }

    /// Deletes under both service names (when the store has the old one), so a forgotten password isn't read back
    /// from the old one.
    fn delete(&self, account: &str) -> Result<()> {
        self.current.delete(account)?;
        match &self.legacy {
            Some(legacy) => legacy.delete(account),
            None => Ok(()),
        }
    }
}

/// Reads `account` from `current`; when it has none, reads it from `legacy` and, if found, copies it to `current`.
/// The legacy entry is kept. A failed copy is logged and the password is still returned. Never logs the password or
/// the account.
pub fn get_with_legacy(current: &dyn SecretStore, legacy: &dyn SecretStore, account: &str) -> Result<Option<String>> {
    if let Some(secret) = current.get(account)? {
        return Ok(Some(secret));
    }
    let Some(secret) = legacy.get(account)? else {
        return Ok(None);
    };
    match current.set(account, &secret) {
        Ok(()) => info!("copied a saved password from the {LEGACY_SERVICE} keyring service to {SERVICE}"),
        Err(e) => warn!("could not copy a saved password to the {SERVICE} keyring service: {e:#}"),
    }
    Ok(Some(secret))
}

/// One keyring service.
#[derive(Debug)]
struct ServiceStore(&'static str);

impl ServiceStore {
    fn entry(&self, account: &str) -> Result<keyring::Entry> {
        keyring::Entry::new(self.0, account).map_err(|e| anyhow!("keyring entry for {account}: {e}"))
    }
}

impl SecretStore for ServiceStore {
    fn get(&self, account: &str) -> Result<Option<String>> {
        match self.entry(account)?.get_password() {
            Ok(secret) => Ok(Some(secret)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(anyhow!("reading keyring entry for {account}: {e}")),
        }
    }

    fn set(&self, account: &str, secret: &str) -> Result<()> {
        self.entry(account)?.set_password(secret).map_err(|e| anyhow!("writing keyring entry for {account}: {e}"))
    }

    fn delete(&self, account: &str) -> Result<()> {
        match self.entry(account)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(anyhow!("deleting keyring entry for {account}: {e}")),
        }
    }
}

/// In-memory store for tests and for running without a keyring.
#[derive(Default)]
pub struct MemoryStore(Mutex<HashMap<String, String>>);

impl SecretStore for MemoryStore {
    fn get(&self, account: &str) -> Result<Option<String>> {
        Ok(self.0.lock().expect("memory store poisoned").get(account).cloned())
    }

    fn set(&self, account: &str, secret: &str) -> Result<()> {
        self.0.lock().expect("memory store poisoned").insert(account.to_owned(), secret.to_owned());
        Ok(())
    }

    fn delete(&self, account: &str) -> Result<()> {
        self.0.lock().expect("memory store poisoned").remove(account);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_store_round_trip() {
        let s = MemoryStore::default();
        assert_eq!(s.get("a").unwrap(), None);
        s.set("a", "pw").unwrap();
        assert_eq!(s.get("a").unwrap().as_deref(), Some("pw"));
        s.delete("a").unwrap();
        assert_eq!(s.get("a").unwrap(), None);
    }

    /// A store whose writes always fail.
    struct ReadOnly(MemoryStore);

    impl SecretStore for ReadOnly {
        fn get(&self, account: &str) -> Result<Option<String>> {
            self.0.get(account)
        }
        fn set(&self, _: &str, _: &str) -> Result<()> {
            Err(anyhow!("read-only"))
        }
        fn delete(&self, _: &str) -> Result<()> {
            Err(anyhow!("read-only"))
        }
    }

    #[test]
    fn current_entry_wins() {
        let (current, legacy) = (MemoryStore::default(), MemoryStore::default());
        current.set("a", "new").unwrap();
        legacy.set("a", "old").unwrap();
        assert_eq!(get_with_legacy(&current, &legacy, "a").unwrap().as_deref(), Some("new"));
        assert_eq!(legacy.get("a").unwrap().as_deref(), Some("old"));
    }

    #[test]
    fn legacy_entry_is_copied_and_kept() {
        let (current, legacy) = (MemoryStore::default(), MemoryStore::default());
        legacy.set("a", "old").unwrap();
        assert_eq!(get_with_legacy(&current, &legacy, "a").unwrap().as_deref(), Some("old"));
        assert_eq!(current.get("a").unwrap().as_deref(), Some("old"));
        assert_eq!(legacy.get("a").unwrap().as_deref(), Some("old"));
    }

    #[test]
    fn no_entry_anywhere() {
        let (current, legacy) = (MemoryStore::default(), MemoryStore::default());
        legacy.set("b", "other").unwrap();
        assert_eq!(get_with_legacy(&current, &legacy, "a").unwrap(), None);
        assert_eq!(current.get("a").unwrap(), None);
    }

    #[test]
    fn failed_copy_still_returns_the_password() {
        let (current, legacy) = (ReadOnly(MemoryStore::default()), MemoryStore::default());
        legacy.set("a", "old").unwrap();
        assert_eq!(get_with_legacy(&current, &legacy, "a").unwrap().as_deref(), Some("old"));
    }

    #[test]
    fn current_read_error_is_returned() {
        struct Broken;
        impl SecretStore for Broken {
            fn get(&self, _: &str) -> Result<Option<String>> {
                Err(anyhow!("locked"))
            }
            fn set(&self, _: &str, _: &str) -> Result<()> {
                Err(anyhow!("locked"))
            }
            fn delete(&self, _: &str) -> Result<()> {
                Err(anyhow!("locked"))
            }
        }
        let legacy = MemoryStore::default();
        legacy.set("a", "old").unwrap();
        assert!(get_with_legacy(&Broken, &legacy, "a").is_err());
    }

    #[test]
    fn keychain_is_data_protection_only_when_sandboxed_on_macos() {
        assert_eq!(keychain_for(true, true), Keychain::DataProtection);
        assert_eq!(keychain_for(true, false), Keychain::Default);
        assert_eq!(keychain_for(false, true), Keychain::Default);
        assert_eq!(keychain_for(false, false), Keychain::Default);
    }

    #[test]
    fn legacy_service_only_in_the_default_store() {
        assert_eq!(legacy_service_for(Keychain::Default), Some(LEGACY_SERVICE));
        assert_eq!(legacy_service_for(Keychain::DataProtection), None);
    }

    #[test]
    #[ignore = "touches the real system keyring; owner runs it on the tablet"]
    fn keyring_round_trip() {
        let s = KeyringStore::new().unwrap();
        s.set("pikvm-desktop-viewer-selftest", "x").unwrap();
        assert_eq!(s.get("pikvm-desktop-viewer-selftest").unwrap().as_deref(), Some("x"));
        s.delete("pikvm-desktop-viewer-selftest").unwrap();
    }
}
