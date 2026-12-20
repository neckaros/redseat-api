//! What a viewer shows of sources before they are added, and how each file loads:
//! [`Previews`]. A search keeps one for its results ([`Sources::previews`]); the people
//! import queue gives one for its items ([`crate::app::person_queue::PersonQueue::previews`]),
//! so a viewer opens either the same way.
//!
//! [`Sources::previews`]: super::Sources::previews

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use rs_plugin_common_interfaces::request::RsRequest;

use super::{
    Playable_, Preview, SourcePreview, SourceTarget, album_previews, lock, not_connected,
    resolve_url, source_preview, unknown, unknown_previews,
};
use crate::app::ServerCopy;
use crate::error::{Error, Result};
use crate::library::LibraryApi;
use rs_plugin_common_interfaces::RsFileType;

/// The files of sources a viewer can show before they are added, by
/// [`SourcePreview::id`]: each loads through the server and its plugins
/// ([`Self::image`], [`Self::thumb`], [`Self::url`]). Cheap to clone; clones share
/// them.
#[derive(Clone)]
pub struct Previews {
    shared: Arc<Shared>,
}

struct Shared {
    copy: ServerCopy,
    library: String,
    /// What each preview loads, and for what (a video of several files plays the one
    /// the target needs).
    requests: Mutex<HashMap<String, (RsRequest, SourceTarget)>>,
}

impl Previews {
    pub(crate) fn new(copy: ServerCopy, library: &str) -> Previews {
        Previews {
            shared: Arc::new(Shared {
                copy,
                library: library.to_owned(),
                requests: Mutex::default(),
            }),
        }
    }

    /// Keeps what `previews` load, for `target`.
    pub(crate) fn insert(&self, previews: Vec<Preview>, target: &SourceTarget) {
        let mut requests = lock(&self.shared.requests);
        for (preview, request) in previews {
            requests.insert(preview.id, (request, target.clone()));
        }
    }

    /// Forgets every preview (a new search).
    pub(crate) fn clear(&self) {
        lock(&self.shared.requests).clear();
    }

    /// What `requests`, found as `key` for `target` elsewhere than a search (a queued
    /// post), let the viewer show, in order: a picture or a video each, or an album's
    /// pictures and videos, asked from the server when its source did not list them; a
    /// link that says nothing of what it is (a file host's page) is read by the server
    /// first ([`super::previewable`]); one it cannot read is passed over, its error
    /// returned only when nothing else can be shown.
    pub(crate) async fn of_requests(
        &self,
        key: &str,
        requests: &[RsRequest],
        target: &SourceTarget,
    ) -> Result<Vec<SourcePreview>> {
        let mut previews = Vec::new();
        let mut unread = None;
        for request in requests {
            if request.kind == Some(RsFileType::Album) {
                previews.extend(album_previews(&self.api()?, key, request.clone()).await?);
            } else if unknown(request) {
                let found = match self.api() {
                    Ok(api) => unknown_previews(&api, key, request).await,
                    Err(error) => Err(error),
                };
                match found {
                    Ok(found) => previews.extend(found),
                    Err(error) => unread = unread.or(Some(error)),
                }
            } else {
                previews.extend(source_preview(key, request));
            }
        }
        if previews.is_empty()
            && let Some(error) = unread
        {
            return Err(error);
        }
        let shown = previews
            .iter()
            .map(|(preview, _)| preview.clone())
            .collect();
        self.insert(previews, target);
        Ok(shown)
    }

    fn api(&self) -> Result<LibraryApi> {
        (self.shared.copy.mirror())
            .library_api(&self.shared.library)
            .ok_or_else(not_connected)
    }

    /// What a preview loads.
    fn request(&self, preview: &SourcePreview) -> Result<(RsRequest, SourceTarget)> {
        (lock(&self.shared.requests).get(&preview.id).cloned())
            .ok_or_else(|| Error::malformed("this preview is gone", None))
    }

    /// A picture, whole ([`super::PreviewKind::Image`]), through the server and its
    /// plugins.
    pub async fn image(&self, preview: &SourcePreview) -> Result<Vec<u8>> {
        let (request, _) = self.request(preview)?;
        self.api()?.process_request_bytes(&request).await
    }

    /// A picture, small: its source's thumbnail when it has one, else the picture.
    pub async fn thumb(&self, preview: &SourcePreview) -> Result<Vec<u8>> {
        let (request, _) = self.request(preview)?;
        let api = self.api()?;
        if let Some(thumb) = &request.thumbnail
            && let Ok(bytes) = api.process_request_bytes(thumb).await
        {
            return Ok(bytes);
        }
        api.process_request_bytes(&request).await
    }

    /// The URL a player opens for a video ([`super::PreviewKind::Video`]), even for a
    /// title whose files are never played here (a book).
    pub async fn url(&self, preview: &SourcePreview) -> Result<String> {
        let (request, target) = self.request(preview)?;
        match resolve_url(request, &self.api()?, &target).await? {
            Playable_::Play(stream) => Ok(stream.url),
            _ => Err(Error::malformed("This video can’t be previewed.", None)),
        }
    }
}
