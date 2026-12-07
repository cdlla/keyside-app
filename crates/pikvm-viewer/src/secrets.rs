//! Password storage. The real store is the platform keyring; tests use `MemoryStore`.

use std::collections::HashMap;
use std::sync::Mutex;

use anyhow::{Result, anyhow};

pub trait SecretStore: Send + Sync {
    fn get(&self, account: &str) -> Result<Option<String>>;
    fn set(&self, account: &str, secret: &str) -> Result<()>;
    fn delete(&self, account: &str) -> Result<()>;
}

const SERVICE: &str = "pikvm-viewer";

/// The platform credential store (macOS Keychain, Secret Service, Windows Credential Manager).
#[derive(Debug)]
pub struct KeyringStore;

impl KeyringStore {
    /// Selects the platform store. keyring 4 (`v1` feature) installs its default store lazily on the
    /// first use; `store_status()` forces that installation and reports whether it succeeded.
    pub fn new() -> Result<KeyringStore> {
        keyring::Entry::store_status().as_ref().map_err(|e| anyhow!("no keyring available: {e}"))?;
        Ok(KeyringStore)
    }

    fn entry(account: &str) -> Result<keyring::Entry> {
        keyring::Entry::new(SERVICE, account).map_err(|e| anyhow!("keyring entry for {account}: {e}"))
    }
}

impl SecretStore for KeyringStore {
    fn get(&self, account: &str) -> Result<Option<String>> {
        match Self::entry(account)?.get_password() {
            Ok(secret) => Ok(Some(secret)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(anyhow!("reading keyring entry for {account}: {e}")),
        }
    }

    fn set(&self, account: &str, secret: &str) -> Result<()> {
        Self::entry(account)?.set_password(secret).map_err(|e| anyhow!("writing keyring entry for {account}: {e}"))
    }

    fn delete(&self, account: &str) -> Result<()> {
        match Self::entry(account)?.delete_credential() {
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

    #[test]
    #[ignore = "touches the real system keyring; owner runs it on the tablet"]
    fn keyring_round_trip() {
        let s = KeyringStore::new().unwrap();
        s.set("pikvm-viewer-selftest", "x").unwrap();
        assert_eq!(s.get("pikvm-viewer-selftest").unwrap().as_deref(), Some("x"));
        s.delete("pikvm-viewer-selftest").unwrap();
    }
}
