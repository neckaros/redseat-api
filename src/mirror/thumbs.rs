//! Thumbnail files: `<thumbs>/<library>/<media>`, as the server stores them (still
//! encrypted in an encrypted library). Their sizes and last use are in the store.

use std::path::PathBuf;

use crate::error::{Error, Result};

pub(super) struct ThumbFiles {
    dir: PathBuf,
}

/// A file name for an id: the id itself when it is plain, else its hex form.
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

impl ThumbFiles {
    pub(super) fn new(dir: PathBuf) -> Self {
        ThumbFiles { dir }
    }

    fn library_dir(&self, library: &str) -> PathBuf {
        self.dir.join(file_name(library))
    }

    fn path(&self, library: &str, media: &str) -> PathBuf {
        self.library_dir(library).join(file_name(media))
    }

    /// The file, when it is there.
    pub(super) async fn read(&self, library: &str, media: &str) -> Option<Vec<u8>> {
        tokio::fs::read(self.path(library, media)).await.ok()
    }

    /// Writes the file whole: to a temporary file, then renamed.
    pub(super) async fn write(&self, library: &str, media: &str, data: &[u8]) -> Result<()> {
        let storage = |e: std::io::Error| Error::storage(format!("thumbnail cache: {e}"));
        let path = self.path(library, media);
        tokio::fs::create_dir_all(self.library_dir(library))
            .await
            .map_err(storage)?;
        let mut temporary = path.clone().into_os_string();
        temporary.push(".part");
        tokio::fs::write(&temporary, data).await.map_err(storage)?;
        tokio::fs::rename(&temporary, &path).await.map_err(storage)
    }

    pub(super) async fn remove(&self, library: &str, media: &str) {
        // Already gone is fine.
        let _ = tokio::fs::remove_file(self.path(library, media)).await;
    }

    pub(super) async fn remove_library(&self, library: &str) {
        let _ = tokio::fs::remove_dir_all(self.library_dir(library)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::file_name;

    #[test]
    fn keeps_plain_ids_and_encodes_others() {
        assert_eq!(file_name("abc-DEF_1"), "abc-DEF_1");
        assert_eq!(file_name("a/b"), "x612f62");
        assert_eq!(file_name(".."), "x2e2e");
        assert_eq!(file_name(""), "x");
    }
}
