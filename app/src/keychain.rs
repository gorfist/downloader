//! Secrets in the OS keychain (macOS Keychain, Windows Credential Manager).
//! Values are cached in memory so the user sees at most one keychain prompt
//! per item per run (an ad-hoc signed app gets asked again after rebuilds).

use engine::SecretStore;
use std::{collections::HashMap, sync::Mutex};

pub struct Keychain {
    service: String,
    cache: Mutex<HashMap<String, Option<String>>>,
}

impl Keychain {
    pub fn new(service: impl Into<String>) -> Self {
        Self {
            service: service.into(),
            cache: Mutex::new(HashMap::new()),
        }
    }

    fn entry(&self, key: &str) -> Option<keyring::Entry> {
        match keyring::Entry::new(&self.service, key) {
            Ok(e) => Some(e),
            Err(e) => {
                tracing::warn!("keychain unavailable: {e}");
                None
            }
        }
    }
}

impl SecretStore for Keychain {
    fn get(&self, key: &str) -> Option<String> {
        if let Some(v) = self.cache.lock().unwrap().get(key) {
            return v.clone();
        }
        let value = self.entry(key).and_then(|e| e.get_password().ok());
        self.cache
            .lock()
            .unwrap()
            .insert(key.to_string(), value.clone());
        value
    }

    fn set(&self, key: &str, value: &str) -> Result<(), String> {
        let entry = self
            .entry(key)
            .ok_or_else(|| "The system keychain isn't available.".to_string())?;
        entry
            .set_password(value)
            .map_err(|e| format!("Couldn't save to the keychain: {e}"))?;
        self.cache
            .lock()
            .unwrap()
            .insert(key.to_string(), Some(value.to_string()));
        Ok(())
    }

    fn delete(&self, key: &str) {
        if let Some(e) = self.entry(key) {
            let _ = e.delete_credential();
        }
        self.cache.lock().unwrap().insert(key.to_string(), None);
    }
}
