//! The cloud session token between runs: the [`TokenStore`] trait, and the stores the
//! apps share: in memory, a file (native), the OS credential store (feature `keyring`).

use std::sync::{Mutex, PoisonError};

/// Keeps the cloud session token between runs: the OS credential store (Windows
/// Credential Manager, the Keychain...). Calls may block on the OS. The token is a
/// credential: never log it.
pub trait TokenStore: Send + Sync {
    /// The saved token, if any.
    fn load(&self) -> Result<Option<String>, String>;
    fn save(&self, token: &str) -> Result<(), String>;
    /// Forgets the token. Not an error when there is none.
    fn clear(&self) -> Result<(), String>;
}

/// A token kept in memory only, for one run: tests, or a host that keeps it itself.
#[derive(Debug, Default)]
pub struct MemoryTokenStore(Mutex<Option<String>>);

impl MemoryTokenStore {
    /// A store already holding `token`.
    pub fn with_token(token: impl Into<String>) -> Self {
        MemoryTokenStore(Mutex::new(Some(token.into())))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<String>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl TokenStore for MemoryTokenStore {
    fn load(&self) -> Result<Option<String>, String> {
        Ok(self.lock().clone())
    }

    fn save(&self, token: &str) -> Result<(), String> {
        *self.lock() = Some(token.to_owned());
        Ok(())
    }

    fn clear(&self) -> Result<(), String> {
        *self.lock() = None;
        Ok(())
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub use file::FileTokenStore;

#[cfg(not(target_arch = "wasm32"))]
mod file {
    use std::io::Write;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    /// A file holding the token, for a portable app: whoever reads the file has the
    /// session, so it is readable by its owner only on Unix. Written whole to a
    /// temporary file of its own (two runs of the same folder may save at once), then
    /// renamed over it.
    #[derive(Debug, Clone)]
    pub struct FileTokenStore {
        path: PathBuf,
    }

    impl FileTokenStore {
        pub fn new(path: impl Into<PathBuf>) -> Self {
            FileTokenStore { path: path.into() }
        }

        /// `<name>.<process>-<save>.tmp` beside the file: unique to this save.
        fn temporary_path(&self) -> PathBuf {
            static SAVES: AtomicU64 = AtomicU64::new(0);
            let save = SAVES.fetch_add(1, Ordering::Relaxed);
            let name = (self.path.file_name())
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            (self.path).with_file_name(format!("{name}.{}-{save}.tmp", std::process::id()))
        }
    }

    /// The error without the secret: an I/O error never holds what was written.
    fn describe(error: std::io::Error) -> String {
        format!("session file: {error}")
    }

    /// Writes `token` to a new file, readable by its owner only on Unix.
    fn write_new(path: &Path, token: &str) -> std::io::Result<()> {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(path)?;
        file.write_all(token.as_bytes())?;
        file.sync_all()
    }

    impl super::TokenStore for FileTokenStore {
        fn load(&self) -> Result<Option<String>, String> {
            match std::fs::read_to_string(&self.path) {
                Ok(token) if token.trim().is_empty() => Ok(None),
                Ok(token) => Ok(Some(token.trim().to_owned())),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(error) => Err(describe(error)),
            }
        }

        fn save(&self, token: &str) -> Result<(), String> {
            if let Some(dir) = self.path.parent() {
                std::fs::create_dir_all(dir).map_err(describe)?;
            }
            let temporary = self.temporary_path();
            let written =
                write_new(&temporary, token).and_then(|()| std::fs::rename(&temporary, &self.path));
            if written.is_err() {
                let _ = std::fs::remove_file(&temporary);
            }
            written.map_err(describe)
        }

        fn clear(&self) -> Result<(), String> {
            match std::fs::remove_file(&self.path) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(describe(error)),
            }
        }
    }
}

#[cfg(all(feature = "keyring", not(target_arch = "wasm32")))]
pub use os::KeyringTokenStore;

#[cfg(all(feature = "keyring", not(target_arch = "wasm32")))]
mod os {
    /// The OS credential store, through the `keyring` crate: Windows Credential Manager,
    /// the macOS and iOS Keychain. On Linux the app enables the backend it wants on its
    /// own `keyring` dependency (`sync-secret-service`...): without one, `keyring` keeps
    /// the token in memory only.
    #[derive(Debug, Clone)]
    pub struct KeyringTokenStore {
        service: String,
        account: String,
    }

    impl KeyringTokenStore {
        /// The credential `account` of `service`: each app keeps its own service name
        /// (`redseat-gpui`, `redseat-exact`).
        pub fn new(service: impl Into<String>, account: impl Into<String>) -> Self {
            KeyringTokenStore {
                service: service.into(),
                account: account.into(),
            }
        }

        fn entry(&self) -> Result<keyring::Entry, String> {
            keyring::Entry::new(&self.service, &self.account).map_err(describe)
        }
    }

    /// `keyring` errors never hold the password; the wording is ours.
    fn describe(error: keyring::Error) -> String {
        format!("credential store: {error}")
    }

    impl super::TokenStore for KeyringTokenStore {
        fn load(&self) -> Result<Option<String>, String> {
            match self.entry()?.get_password() {
                Ok(token) if token.is_empty() => Ok(None),
                Ok(token) => Ok(Some(token)),
                Err(keyring::Error::NoEntry) => Ok(None),
                Err(error) => Err(describe(error)),
            }
        }

        fn save(&self, token: &str) -> Result<(), String> {
            self.entry()?.set_password(token).map_err(describe)
        }

        fn clear(&self) -> Result<(), String> {
            match self.entry()?.delete_credential() {
                Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
                Err(error) => Err(describe(error)),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip(store: &dyn TokenStore) {
        store.clear().unwrap();
        assert_eq!(store.load().unwrap(), None);
        store.save("token-1").unwrap();
        assert_eq!(store.load().unwrap().as_deref(), Some("token-1"));
        store.save("token-2").unwrap();
        assert_eq!(store.load().unwrap().as_deref(), Some("token-2"));
        store.clear().unwrap();
        assert_eq!(store.load().unwrap(), None);
        // Clearing twice is fine.
        store.clear().unwrap();
    }

    #[test]
    fn memory_store_round_trip() {
        round_trip(&MemoryTokenStore::default());
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn file_store_round_trip() {
        let dir = std::env::temp_dir().join(format!("redseat-api-session-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = FileTokenStore::new(dir.join("session-token"));
        round_trip(&store);
        // A missing folder is made on the first save, and no temporary file stays.
        let leftovers: Vec<_> = (std::fs::read_dir(&dir).unwrap())
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
