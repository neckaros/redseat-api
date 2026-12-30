//! Files this device downloads itself, then sends ([`Uploads::fetch`]): an encrypted
//! library's server cannot write what it would download.

use std::path::{Path, PathBuf};
use std::sync::{OnceLock, Weak};
use std::time::Duration;

use reqwest::header::CONTENT_TYPE;
use tokio::io::AsyncWriteExt as _;

use super::send::{SentFile, UploadTarget, io_error, link_name, mime_of, moved, new_id};
use super::{Shared, UploadStatus, Uploads};
use crate::app::page_capture::pictures::{self, Ask, Refusal};
use crate::error::{Error, Result};
use crate::types::media::DEFAULT_MIME;

/// A site saying nothing for this long is given up.
const SILENCE: Duration = Duration::from_secs(30);

/// A file to download.
pub(super) struct Fetch {
    ask: Ask,
    /// What the user calls it: its address names it otherwise.
    title: Option<String>,
    /// Where it is written until it is sent.
    folder: PathBuf,
}

/// A file taken away once sent, or given up.
pub(super) struct Temporary(PathBuf);

impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

impl Uploads {
    /// Has this device download the file of `ask`, then send it to `target`'s library: for
    /// an encrypted one, which takes no link. Listed at once by the id returned; it is kept
    /// in `folder` (the app's cache) until it is sent. Called `title`, or by its address.
    pub fn fetch(
        &self,
        target: UploadTarget,
        ask: Ask,
        title: Option<String>,
        folder: &Path,
    ) -> String {
        let name = title.clone().unwrap_or_else(|| link_name(&ask.url));
        let fetch = Fetch {
            ask,
            title,
            folder: folder.to_owned(),
        };
        let id = self.shared.add_fetch(&target, name, fetch);
        self.shared.tell();
        id
    }
}

impl Fetch {
    /// Downloads the file of the add `id`.
    pub(super) async fn get(
        self,
        shared: &Weak<Shared>,
        id: &str,
    ) -> Result<(SentFile, Temporary)> {
        moved(shared, id, UploadStatus::Downloading, 0, None);
        let name = link_name(&self.ask.url);
        static CLIENT: OnceLock<Option<reqwest::Client>> = OnceLock::new();
        let client = CLIENT.get_or_init(|| {
            let client = reqwest::Client::builder().read_timeout(SILENCE);
            pictures::without_redirects(client).build().ok()
        });
        let mut answer = (pictures::answer(client.as_ref(), self.ask).await).map_err(refused)?;
        let total = answer.content_length();
        let mime = answer.headers().get(CONTENT_TYPE);
        let mime = mime.and_then(|mime| mime.to_str().ok()).unwrap_or_default();
        let mime = mime.split(';').next().unwrap_or_default().trim();
        let mime = mime.to_ascii_lowercase();
        // Only a server makes the file of a playlist.
        if mime.ends_with("mpegurl") || mime == "application/dash+xml" {
            return Err(failed("A playlist can’t be added to an encrypted library."));
        }

        (tokio::fs::create_dir_all(&self.folder).await).map_err(io_error)?;
        let path = self.folder.join(new_id());
        let kept = Temporary(path.clone());
        let mut file = tokio::fs::File::create(&path).await.map_err(io_error)?;
        let mut current = 0;
        let lost = |_| refused(Refusal::Unknown);
        while let Some(part) = answer.chunk().await.map_err(lost)? {
            file.write_all(&part).await.map_err(io_error)?;
            current += part.len() as u64;
            moved(shared, id, UploadStatus::Downloading, current, total);
        }
        file.flush().await.map_err(io_error)?;

        let (name, mimetype) = named(name, &mime);
        let name = titled(self.title, name);
        let file = SentFile {
            name: Some(name),
            mimetype,
            ..SentFile::new(path)
        };
        Ok((file, kept))
    }
}

/// What the file is called and its type, `mime` being what its site says: an address often
/// has no extension, and a site may say nothing of the type.
fn named(name: String, mime: &str) -> (String, Option<String>) {
    let Some((_, kind)) =
        (mime.split_once('/')).filter(|(what, _)| ["image", "video"].contains(what))
    else {
        return (name, None);
    };
    let extension = match kind {
        _ if mime_of(&name) != DEFAULT_MIME => None,
        "jpeg" => Some("jpg"),
        "quicktime" => Some("mov"),
        "x-matroska" => Some("mkv"),
        // "webp", "mp4".
        kind => Some(kind).filter(|kind| kind.chars().all(|c| c.is_ascii_alphanumeric())),
    };
    let name = match extension {
        Some(extension) => format!("{name}.{extension}"),
        None => name,
    };
    (name, Some(mime.to_owned()))
}

/// The file `name` called `title`, its extension kept.
fn titled(title: Option<String>, name: String) -> String {
    let Some(title) = title else {
        return name;
    };
    // A file's name is no path.
    let title = title.replace(['/', '\\'], "-");
    match name.rsplit_once('.') {
        Some((_, extension)) if mime_of(&name) != DEFAULT_MIME => format!("{title}.{extension}"),
        _ => title,
    }
}

/// It could not even be asked.
pub(super) fn not_downloaded() -> Error {
    refused(Refusal::Unknown)
}

fn refused(refusal: Refusal) -> Error {
    failed(match refusal {
        Refusal::NoPicture => "The site doesn’t give this file.",
        Refusal::Unknown => "The file could not be downloaded.",
    })
}

fn failed(message: &str) -> Error {
    Error::Network {
        message: message.to_owned(),
        path: None,
    }
}

#[cfg(test)]
mod tests {
    use super::{named, titled};

    #[test]
    fn a_file_is_called_by_its_address_and_its_type() {
        let named = |name: &str, mime: &str| named(name.to_owned(), mime);
        let jpeg = Some("image/jpeg".to_owned());
        assert_eq!(named("a.jpg", "image/jpeg"), ("a.jpg".into(), jpeg.clone()));
        assert_eq!(named("photo", "image/jpeg"), ("photo.jpg".into(), jpeg));
        let webp = Some("image/webp".to_owned());
        assert_eq!(named("photo", "image/webp"), ("photo.webp".into(), webp));
        // Nothing useful said: its name tells.
        assert_eq!(
            named("a.mp4", "application/octet-stream"),
            ("a.mp4".into(), None)
        );
    }

    #[test]
    fn a_title_keeps_the_file_s_extension() {
        let titled = |title: Option<&str>, name: &str| titled(title.map(Into::into), name.into());
        assert_eq!(
            titled(Some("At the sea 1.2"), "a.jpg"),
            "At the sea 1.2.jpg"
        );
        assert_eq!(titled(Some("Day 1/2"), "photo.webp"), "Day 1-2.webp");
        assert_eq!(titled(Some("At the sea"), "photo"), "At the sea");
        assert_eq!(titled(None, "a.jpg"), "a.jpg");
    }
}
