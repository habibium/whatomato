use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::OnceLock,
};

use chrono::{DateTime, Utc};
use etcetera::BaseStrategy;
use serde::{Deserialize, Serialize};

use crate::failure::Failure;

const SERVICE: &str = "whatomato";
const USER: &str = "login";
const FILE_NAME: &str = "credentials.json";

/// A saved device sign-in. Debug output leaves the tokens out.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Credential {
    pub server: String,
    pub client_id: String,
    pub token_endpoint: String,
    pub revocation_endpoint: String,
    pub resource: String,
    pub access_token: String,
    pub refresh_token: String,
    pub expires_at: DateTime<Utc>,
}

impl std::fmt::Debug for Credential {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Credential")
            .field("server", &self.server)
            .field("client_id", &self.client_id)
            .finish_non_exhaustive()
    }
}

pub struct Store {
    dir: PathBuf,
    keyring: bool,
}

impl Store {
    /// The sign-in for this user: the system keychain, or a file under the config directory.
    pub fn user() -> Result<Self, Failure> {
        Ok(Self {
            dir: config_dir()?.join("whatomato"),
            keyring: true,
        })
    }

    #[cfg(test)]
    pub const fn at(dir: PathBuf) -> Self {
        Self {
            dir,
            keyring: false,
        }
    }

    pub fn load(&self) -> Result<Option<Credential>, Failure> {
        if self.keyring {
            match keyring_get() {
                Secret::Value(raw) => return parse(&raw),
                Secret::Missing | Secret::Unavailable => {}
            }
        }
        let path = self.dir.join(FILE_NAME);
        if !path.exists() {
            return Ok(None);
        }
        let raw = fs::read_to_string(&path).map_err(Failure::message)?;
        parse(&raw)
    }

    pub fn save(&self, credential: &Credential) -> Result<(), Failure> {
        let raw = serde_json::to_string(credential).map_err(Failure::message)?;
        if self.keyring && keyring_set(&raw) {
            let _ = fs::remove_file(self.dir.join(FILE_NAME));
            return Ok(());
        }
        if self.keyring {
            let _ = keyring_delete();
        }
        write_file(&self.dir.join(FILE_NAME), raw.as_bytes())
    }

    pub fn delete(&self) -> Result<(), Failure> {
        if self.keyring {
            let _ = keyring_delete();
        }
        let path = self.dir.join(FILE_NAME);
        if path.exists() {
            fs::remove_file(path).map_err(Failure::message)?;
        }
        Ok(())
    }
}

fn parse(raw: &str) -> Result<Option<Credential>, Failure> {
    if raw.trim().is_empty() {
        return Ok(None);
    }
    serde_json::from_str(raw)
        .map(Some)
        .map_err(|_| Failure::Message("The saved sign-in couldn't be read. Sign in again.".into()))
}

fn config_dir() -> Result<PathBuf, Failure> {
    let strategy = etcetera::base_strategy::choose_base_strategy().map_err(Failure::message)?;
    Ok(strategy.config_dir())
}

fn write_file(path: &Path, bytes: &[u8]) -> Result<(), Failure> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(Failure::message)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(parent, fs::Permissions::from_mode(0o700))
                .map_err(Failure::message)?;
        }
    }
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path).map_err(Failure::message)?;
    file.write_all(bytes).map_err(Failure::message)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).map_err(Failure::message)?;
    }
    Ok(())
}

enum Secret {
    Value(String),
    Missing,
    Unavailable,
}

fn keyring_get() -> Secret {
    off_runtime(|| {
        let Some(entry) = keyring_entry() else {
            return Secret::Unavailable;
        };
        match entry.get_password() {
            Ok(value) => Secret::Value(value),
            Err(error) if missing(&error) => Secret::Missing,
            Err(_) => Secret::Unavailable,
        }
    })
}

fn keyring_set(secret: &str) -> bool {
    let secret = secret.to_owned();
    off_runtime(move || keyring_entry().is_some_and(|entry| entry.set_password(&secret).is_ok()))
}

fn keyring_delete() -> bool {
    off_runtime(|| {
        let Some(entry) = keyring_entry() else {
            return false;
        };
        match entry.delete_credential() {
            Ok(()) => true,
            Err(error) if missing(&error) => true,
            Err(_) => false,
        }
    })
}

/// Secret Service starts its own runtime. That panics on a tokio worker, so the keychain is
/// touched from a plain thread.
fn off_runtime<T: Send>(work: impl FnOnce() -> T + Send) -> T {
    std::thread::scope(|scope| {
        scope
            .spawn(work)
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    })
}

fn keyring_entry() -> Option<keyring_core::Entry> {
    if !install_keyring() {
        return None;
    }
    keyring_core::Entry::new(SERVICE, USER).ok()
}

const fn missing(error: &keyring_core::Error) -> bool {
    matches!(error, keyring_core::Error::NoEntry)
}

fn install_keyring() -> bool {
    static READY: OnceLock<bool> = OnceLock::new();
    *READY.get_or_init(install_native)
}

#[cfg(target_os = "linux")]
fn install_native() -> bool {
    zbus_secret_service_keyring_store::Store::new()
        .map(|store| {
            keyring_core::set_default_store(store);
        })
        .is_ok()
}

#[cfg(target_os = "macos")]
fn install_native() -> bool {
    apple_native_keyring_store::keychain::Store::new()
        .map(|store| {
            keyring_core::set_default_store(store);
        })
        .is_ok()
}

#[cfg(target_os = "windows")]
fn install_native() -> bool {
    windows_native_keyring_store::Store::new()
        .map(|store| {
            keyring_core::set_default_store(store);
        })
        .is_ok()
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
fn install_native() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_file_is_private_to_the_user() {
        let dir = std::env::temp_dir().join(format!(
            "whatomato-store-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        let store = Store::at(dir.clone());
        let credential = Credential {
            server: "http://localhost:5173".into(),
            client_id: "http://localhost:5173/oauth/cli.json".into(),
            token_endpoint: "http://localhost:5173/oauth/token".into(),
            revocation_endpoint: "http://localhost:5173/oauth/revoke".into(),
            resource: "http://localhost:5173/mcp".into(),
            access_token: "whatomato_at_test".into(),
            refresh_token: "whatomato_rt_test".into(),
            expires_at: DateTime::UNIX_EPOCH,
        };
        store.save(&credential).unwrap();
        let loaded = store.load().unwrap().unwrap();
        assert_eq!(loaded, credential);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let file = dir.join(FILE_NAME);
            let mode = fs::metadata(&file).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
            let dir_mode = fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
            assert_eq!(dir_mode, 0o700);
        }
        store.delete().unwrap();
        assert!(store.load().unwrap().is_none());
        let _ = fs::remove_dir_all(dir);
    }
}
