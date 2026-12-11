//! Thumbnail bytes, behind [`ThumbStore`]: files ([`ThumbDir`]) on native targets,
//! `<thumbs>/<library>/<key>-<version>`, as the server stores them (still encrypted in
//! an encrypted library). Their sizes and last use are in the [`super::MirrorStore`].

use std::collections::HashMap;
#[cfg(not(target_arch = "wasm32"))]
use std::path::PathBuf;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

#[cfg(not(target_arch = "wasm32"))]
use crate::error::Error;
use crate::error::Result;
use crate::transport::MaybeSend;

/// Where the mirror keeps thumbnail bytes, by library and name. It decides nothing:
/// the mirror tells it what to keep and what to remove. A name holds the thumbnail's
/// version (`<key>-<version>`, see [`stored_name`]): a new version is a new name, and
/// the mirror removes the older one.
#[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
pub trait ThumbStore: MaybeSend {
    /// The thumbnail, when it is there.
    async fn read(&self, library: &str, name: &str) -> Option<Vec<u8>>;
    /// Stores the thumbnail whole, replacing an earlier one: a read never gets part of
    /// it. After an error, it is not stored.
    async fn write(&self, library: &str, name: &str, data: &[u8]) -> Result<()>;
    /// Removes the thumbnail. Already gone is fine.
    async fn remove(&self, library: &str, name: &str);
    /// Removes every thumbnail of a library.
    async fn remove_library(&self, library: &str);
    /// Removes every thumbnail.
    async fn clear(&self);

    /// Whether the thumbnails are files an app can open by path ([`Self::paths`]).
    #[cfg(not(target_arch = "wasm32"))]
    fn has_paths(&self) -> bool {
        false
    }

    /// The files of thumbnails, in the order of `names`: `None` for one that is not
    /// there. All `None` without [`Self::has_paths`].
    #[cfg(not(target_arch = "wasm32"))]
    async fn paths(&self, library: &str, names: Vec<String>) -> Vec<Option<PathBuf>> {
        let _ = library;
        vec![None; names.len()]
    }
}

/// The name of the thumbnail of `key` at `version` in its [`ThumbStore`]:
/// `<key>-<version>`, the version's characters other than ASCII letters, digits, `.`
/// and `_` turned into `_` (a media's `3:18000` is `3_18000`). The version then holds
/// no `-`, so two keys never share a name.
pub(super) fn stored_name(key: &str, version: &str) -> String {
    let version: String = version
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!("{key}-{version}")
}

/// The mirror's thumbnails: their [`ThumbStore`], named by key and version, and the
/// locks that keep a thumbnail and its record together.
pub(super) struct Thumbs {
    store: Arc<dyn ThumbStore>,
    /// Serializes storing a thumbnail with its record, per media (striped by hash).
    publishing: Vec<tokio::sync::Mutex<()>>,
    /// One download at a time per thumbnail: a second caller waits for the first,
    /// then finds it cached. An entry only the map holds is unused.
    fetching: Mutex<HashMap<(String, String), FetchLock>>,
}

/// Held while a thumbnail downloads.
type FetchLock = Arc<tokio::sync::Mutex<()>>;

const PUBLISH_STRIPES: usize = 64;

impl Thumbs {
    pub(super) fn new(store: Arc<dyn ThumbStore>) -> Self {
        Thumbs {
            store,
            publishing: (0..PUBLISH_STRIPES)
                .map(|_| tokio::sync::Mutex::new(()))
                .collect(),
            fetching: Mutex::default(),
        }
    }

    /// The lock to hold while storing the thumbnail of `key` with its record.
    pub(super) fn publish_lock(&self, library: &str, key: &str) -> &tokio::sync::Mutex<()> {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        (library, key).hash(&mut hasher);
        &self.publishing[hasher.finish() as usize % PUBLISH_STRIPES]
    }

    /// Every publish lock, held: nothing is published until they are dropped.
    pub(super) async fn publish_all(&self) -> Vec<tokio::sync::MutexGuard<'_, ()>> {
        let mut held = Vec::with_capacity(PUBLISH_STRIPES);
        // Always in the same order, and a publication takes only one: no deadlock.
        for lock in &self.publishing {
            held.push(lock.lock().await);
        }
        held
    }

    /// The lock to hold while downloading the thumbnail of `key`.
    pub(super) fn fetch_lock(&self, library: &str, key: &str) -> FetchLock {
        let mut fetching = self.fetching.lock().unwrap_or_else(PoisonError::into_inner);
        fetching.retain(|_, lock| Arc::strong_count(lock) > 1);
        let lock = fetching.entry((library.to_owned(), key.to_owned()));
        Arc::clone(lock.or_default())
    }

    pub(super) async fn read(&self, library: &str, key: &str, version: &str) -> Option<Vec<u8>> {
        self.store.read(library, &stored_name(key, version)).await
    }

    /// Callers hold [`Self::publish_lock`] with the record.
    pub(super) async fn write(
        &self,
        library: &str,
        key: &str,
        version: &str,
        data: &[u8],
    ) -> Result<()> {
        (self.store.write(library, &stored_name(key, version), data)).await
    }

    pub(super) async fn remove(&self, library: &str, key: &str, version: &str) {
        self.store.remove(library, &stored_name(key, version)).await;
    }

    pub(super) async fn remove_library(&self, library: &str) {
        self.store.remove_library(library).await;
    }

    pub(super) async fn clear(&self) {
        self.store.clear().await;
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn has_paths(&self) -> bool {
        self.store.has_paths()
    }

    /// The file of the thumbnail of `key` at `version`, when it is there.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) async fn path(&self, library: &str, key: &str, version: &str) -> Option<PathBuf> {
        self.paths(library, &[(key, version)]).await.pop().flatten()
    }

    /// The files of the thumbnails of these keys at these versions, in order.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) async fn paths(
        &self,
        library: &str,
        thumbs: &[(&str, &str)],
    ) -> Vec<Option<PathBuf>> {
        let names = (thumbs.iter())
            .map(|(key, version)| stored_name(key, version))
            .collect();
        let paths = self.store.paths(library, names).await;
        if paths.len() == thumbs.len() {
            paths
        } else {
            vec![None; thumbs.len()]
        }
    }
}

/// [`ThumbStore`] in a folder: one file per thumbnail, `<dir>/<library>/<name>`, the
/// name as the mirror gives it (`<key>-<version>`, hex encoded when it is not plain).
/// Its file work runs on the tokio runtime it was made in, so it can be awaited from
/// any executor.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Clone)]
pub struct ThumbDir {
    dir: PathBuf,
    runtime: Option<tokio::runtime::Handle>,
}

/// A file name for an id: the id itself when it is plain, else its hex form.
#[cfg(not(target_arch = "wasm32"))]
fn file_name(id: &str) -> String {
    let plain = !id.is_empty()
        && id.len() <= 100
        && !id.starts_with('.')
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.');
    if plain {
        id.to_owned()
    } else {
        let hex: String = id.bytes().map(|b| format!("{b:02x}")).collect();
        format!("x{hex}")
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl ThumbDir {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        ThumbDir {
            dir: dir.into(),
            runtime: tokio::runtime::Handle::try_current().ok(),
        }
    }

    /// Runs file work on the blocking threads of the folder's runtime.
    async fn blocking<T: Send + Default + 'static>(
        &self,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> T {
        (super::runtime::blocking(self.runtime.as_ref(), work).await).unwrap_or_default()
    }

    fn library_dir(&self, library: &str) -> PathBuf {
        self.dir.join(file_name(library))
    }

    fn path(&self, library: &str, name: &str) -> PathBuf {
        self.library_dir(library).join(file_name(name))
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[async_trait::async_trait]
impl ThumbStore for ThumbDir {
    async fn read(&self, library: &str, name: &str) -> Option<Vec<u8>> {
        let path = self.path(library, name);
        self.blocking(move || std::fs::read(path).ok()).await
    }

    /// Writes the file whole: to a temporary file of its own, then renamed over the
    /// cached one. A failed replacement is an error, so no record is written for bytes
    /// that are not there.
    async fn write(&self, library: &str, name: &str, data: &[u8]) -> Result<()> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = self.path(library, name);
        let folder = self.library_dir(library);
        let data = data.to_vec();
        let written = self.blocking(move || -> Option<std::io::Result<()>> {
            let write = || {
                std::fs::create_dir_all(folder)?;
                let mut temporary = path.clone().into_os_string();
                temporary.push(format!(
                    ".{}-{}.part",
                    std::process::id(),
                    NEXT.fetch_add(1, Ordering::Relaxed)
                ));
                let replaced = std::fs::write(&temporary, &data)
                    .and_then(|()| std::fs::rename(&temporary, &path));
                if replaced.is_err() {
                    let _ = std::fs::remove_file(&temporary);
                }
                replaced
            };
            Some(write())
        });
        match written.await {
            Some(Ok(())) => Ok(()),
            Some(Err(e)) => Err(Error::storage(format!("thumbnail cache: {e}"))),
            None => Err(Error::storage("thumbnail cache: the write was stopped")),
        }
    }

    async fn remove(&self, library: &str, name: &str) {
        // Already gone is fine.
        let path = self.path(library, name);
        self.blocking(move || {
            let _ = std::fs::remove_file(path);
        })
        .await;
    }

    async fn remove_library(&self, library: &str) {
        let folder = self.library_dir(library);
        self.blocking(move || {
            let _ = std::fs::remove_dir_all(folder);
        })
        .await;
    }

    async fn clear(&self) {
        let folder = self.dir.clone();
        self.blocking(move || {
            let _ = std::fs::remove_dir_all(folder);
        })
        .await;
    }

    fn has_paths(&self) -> bool {
        true
    }

    async fn paths(&self, library: &str, names: Vec<String>) -> Vec<Option<PathBuf>> {
        let paths: Vec<PathBuf> = (names.iter())
            .map(|name| self.path(library, name))
            .collect();
        self.blocking(move || {
            (paths.into_iter())
                .map(|path| path.is_file().then_some(path))
                .collect()
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::{ThumbDir, Thumbs, file_name, stored_name};

    #[tokio::test]
    async fn writes_of_one_thumbnail_under_its_lock_all_succeed() {
        let dir = std::env::temp_dir().join(format!(
            "redseat-thumbs-test-{}-{}",
            std::process::id(),
            line!()
        ));
        let files =
            std::sync::Arc::new(Thumbs::new(std::sync::Arc::new(ThumbDir::new(dir.clone()))));
        let data = vec![7u8; 64 * 1024];
        let writes: Vec<_> = (0..16)
            .map(|_| {
                let files = files.clone();
                let data = data.clone();
                tokio::spawn(async move {
                    let _publishing = files.publish_lock("lib", "media").lock().await;
                    files.write("lib", "media", "1:2", &data).await
                })
            })
            .collect();
        for write in writes {
            write.await.unwrap().unwrap();
        }
        assert_eq!(files.read("lib", "media", "1:2").await, Some(data));
        // No temporary file is left behind.
        let mut entries = tokio::fs::read_dir(dir.join("lib")).await.unwrap();
        let mut names = Vec::new();
        while let Some(entry) = entries.next_entry().await.unwrap() {
            names.push(entry.file_name());
        }
        assert_eq!(names, ["media-1_2"]);
        let _ = tokio::fs::remove_dir_all(dir).await;
    }

    #[test]
    fn keeps_plain_ids_and_encodes_others() {
        assert_eq!(file_name("abc-DEF_1"), "abc-DEF_1");
        assert_eq!(file_name("a/b"), "x612f62");
        assert_eq!(file_name(".."), "x2e2e");
        assert_eq!(file_name(""), "x");
    }

    #[test]
    fn names_a_thumbnail_by_its_key_and_version() {
        assert_eq!(stored_name("m1", "3:18000"), "m1-3_18000");
        assert_eq!(stored_name("serie.s1", "1.2.3"), "serie.s1-1.2.3");
        // The version holds no `-`: the last one splits the key from it.
        assert_eq!(stored_name("a-1", "2"), "a-1-2");
        assert_eq!(stored_name("a", "1-2"), "a-1_2");
        assert_eq!(file_name(&stored_name("m1", "0:10")), "m1-0_10");
    }
}
