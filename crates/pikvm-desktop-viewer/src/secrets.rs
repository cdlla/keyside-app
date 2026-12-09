//! Password storage. The real store is the platform keyring; tests use `MemoryStore`.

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

/// The platform credential store (macOS Keychain, Secret Service, Windows Credential Manager).
///
/// Reads fall back to the service name from before the rename; see [`get_with_legacy`].
#[derive(Debug)]
pub struct KeyringStore {
    current: ServiceStore,
    legacy: ServiceStore,
}

impl KeyringStore {
    /// Selects the platform store. keyring 4 (`v1` feature) installs its default store lazily on the
    /// first use; `store_status()` forces that installation and reports whether it succeeded.
    pub fn new() -> Result<KeyringStore> {
        keyring::Entry::store_status().as_ref().map_err(|e| anyhow!("no keyring available: {e}"))?;
        Ok(KeyringStore { current: ServiceStore(SERVICE), legacy: ServiceStore(LEGACY_SERVICE) })
    }
}

impl SecretStore for KeyringStore {
    fn get(&self, account: &str) -> Result<Option<String>> {
        get_with_legacy(&self.current, &self.legacy, account)
    }

    fn set(&self, account: &str, secret: &str) -> Result<()> {
        self.current.set(account, secret)
    }

    /// Deletes under both service names, so a forgotten password isn't read back from the old one.
    fn delete(&self, account: &str) -> Result<()> {
        self.current.delete(account)?;
        self.legacy.delete(account)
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
    #[ignore = "touches the real system keyring; owner runs it on the tablet"]
    fn keyring_round_trip() {
        let s = KeyringStore::new().unwrap();
        s.set("pikvm-desktop-viewer-selftest", "x").unwrap();
        assert_eq!(s.get("pikvm-desktop-viewer-selftest").unwrap().as_deref(), Some("x"));
        s.delete("pikvm-desktop-viewer-selftest").unwrap();
    }
}
