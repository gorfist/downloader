//! Where passwords and other secrets live. The desktop app plugs in the OS
//! keychain; tests and the CLI use memory.

use std::{collections::HashMap, sync::Mutex};

pub trait SecretStore: Send + Sync {
    fn get(&self, key: &str) -> Option<String>;
    fn set(&self, key: &str, value: &str) -> Result<(), String>;
    fn delete(&self, key: &str);
}

#[derive(Default)]
pub struct MemorySecrets(Mutex<HashMap<String, String>>);

impl SecretStore for MemorySecrets {
    fn get(&self, key: &str) -> Option<String> {
        self.0.lock().unwrap().get(key).cloned()
    }
    fn set(&self, key: &str, value: &str) -> Result<(), String> {
        self.0.lock().unwrap().insert(key.into(), value.into());
        Ok(())
    }
    fn delete(&self, key: &str) {
        self.0.lock().unwrap().remove(key);
    }
}

/// Headers that carry secrets and must never be stored in plain text.
pub fn is_secret_header(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "cookie" | "authorization" | "proxy-authorization"
    )
}

pub(crate) fn download_creds_key(id: i64) -> String {
    format!("download:{id}:credentials")
}

pub(crate) fn download_headers_key(id: i64) -> String {
    format!("download:{id}:headers")
}

pub(crate) fn site_password_key(pattern: &str) -> String {
    format!("site:{}:password", pattern.to_ascii_lowercase())
}

pub(crate) const PROXY_PASSWORD_KEY: &str = "proxy:password";
pub(crate) const VAULT_KEY_KEY: &str = "vault:key";
