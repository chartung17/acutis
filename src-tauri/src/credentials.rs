//! Account secrets. They live only in the operating system's keychain (Windows Credential
//! Manager, macOS Keychain, or the Secret Service on Linux), never in SQLite or on disk.

use std::collections::HashMap;
use std::sync::Mutex;

use crate::error::{AppError, AppResult};

const SERVICE: &str = "dev.acutis.mail";

/// All methods may block; call them from a blocking task.
pub trait SecretStore: Send + Sync {
    fn set(&self, key: &str, secret: &str) -> AppResult<()>;
    fn get(&self, key: &str) -> AppResult<Option<String>>;
    fn delete(&self, key: &str) -> AppResult<()>;
}

/// Keychain entry name for an account's password.
pub fn password_key(email: &str) -> String {
    format!("password:{}", email.trim().to_lowercase())
}

/// Keychain entry name for a Google account's refresh token.
pub fn oauth_key(email: &str) -> String {
    format!("oauth:{}", email.trim().to_lowercase())
}

pub struct KeychainStore;

fn keychain_error(err: keyring::Error) -> AppError {
    match err {
        keyring::Error::NoDefaultStore => AppError::Keychain(
            "no keychain is available. On Linux, install and unlock a Secret Service provider such as GNOME Keyring or KWallet"
                .to_string(),
        ),
        other => AppError::Keychain(other.to_string()),
    }
}

impl SecretStore for KeychainStore {
    fn set(&self, key: &str, secret: &str) -> AppResult<()> {
        keyring::Entry::new(SERVICE, key)
            .and_then(|e| e.set_password(secret))
            .map_err(keychain_error)
    }

    fn get(&self, key: &str) -> AppResult<Option<String>> {
        match keyring::Entry::new(SERVICE, key).and_then(|e| e.get_password()) {
            Ok(secret) => Ok(Some(secret)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(keychain_error(e)),
        }
    }

    fn delete(&self, key: &str) -> AppResult<()> {
        match keyring::Entry::new(SERVICE, key).and_then(|e| e.delete_credential()) {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(keychain_error(e)),
        }
    }
}

/// In-memory store for tests.
#[derive(Default)]
pub struct MemoryStore(Mutex<HashMap<String, String>>);

impl SecretStore for MemoryStore {
    fn set(&self, key: &str, secret: &str) -> AppResult<()> {
        self.0.lock().unwrap().insert(key.into(), secret.into());
        Ok(())
    }

    fn get(&self, key: &str) -> AppResult<Option<String>> {
        Ok(self.0.lock().unwrap().get(key).cloned())
    }

    fn delete(&self, key: &str) -> AppResult<()> {
        self.0.lock().unwrap().remove(key);
        Ok(())
    }
}
