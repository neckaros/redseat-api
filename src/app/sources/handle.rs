//! [`Sources`] for an app built with UniFFI (feature `uniffi`, native targets): the
//! TV app's native module makes a [`SourcesHandle`] from its server copy
//! ([`SourcesHandle::new`]: a `ServerCopy` does not cross UniFFI), and the app drives
//! the search through it and hears its changes through a [`SourcesListener`] it
//! implements.
//!
//! The handle keeps [`Sources`]' rules and wording; its records are the same
//! ([`SourcesView`], [`SourcePreview`], [`SourceStream`]). What differs is how it runs
//! for a foreign app:
//!
//! - UniFFI polls an async method from the app's thread, outside any runtime: each
//!   runs its work on the copy's runtime and only waits for its end there.
//! - The listener is async and called one call at a time, from the copy's runtime,
//!   never while the app waits for Rust: the changes that came meanwhile make one
//!   call, with the view as it is then.
//! - A foreign app cannot count on dropping the handle: [`SourcesHandle::stop`] stops
//!   the search, everything under way and the listener at once.

use std::future::Future;
use std::sync::{Arc, Mutex};

use tokio::sync::{mpsc, oneshot};

use super::{QualityOrder, SourcePreview, SourceStream, SourceTarget, Sources, SourcesView, lock};
use crate::app::ServerCopy;
use crate::mirror::runtime::{Task, spawn};

/// Why a call of a [`SourcesHandle`] failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, uniffi::Error)]
pub enum SourcesError {
    /// The search was stopped ([`SourcesHandle::stop`]).
    #[error("The search was stopped.")]
    Stopped,
    /// What went wrong, as the app shows it.
    #[error("{message}")]
    Failed { message: String },
}

impl From<crate::Error> for SourcesError {
    fn from(error: crate::Error) -> Self {
        SourcesError::Failed {
            message: error.to_string(),
        }
    }
}

impl From<uniffi::UnexpectedUniFFICallbackError> for SourcesError {
    fn from(error: uniffi::UnexpectedUniFFICallbackError) -> Self {
        SourcesError::Failed {
            message: error.reason,
        }
    }
}

/// Told each change of a search, implemented by the app: the view to show. Called
/// from the copy's runtime, one call at a time (the next waits for this one), the
/// changes that came meanwhile in one call. An error it gives back is ignored.
#[uniffi::export(with_foreign)]
#[async_trait::async_trait]
pub trait SourcesListener: Send + Sync {
    async fn on_change(&self, view: SourcesView) -> Result<(), SourcesError>;
}

/// A search of a title's sources, for an app built with UniFFI: [`Sources`] with
/// owned arguments, async calls run on the copy's runtime, and an explicit stop.
#[derive(uniffi::Object)]
pub struct SourcesHandle {
    /// Taken by [`Self::stop`]. Its lock is never held across an await.
    sources: Mutex<Option<Arc<Sources>>>,
    /// Hands the changes to the listener.
    delivery: Task,
    /// The async calls under way on the copy's runtime, stopped with the handle.
    calls: Mutex<Vec<Arc<Task>>>,
}

/// Stops a call's work when the app stops waiting for it (its future dropped).
struct StopOnDrop(Arc<Task>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl Drop for SourcesHandle {
    fn drop(&mut self) {
        self.delivery.abort();
    }
}

impl SourcesHandle {
    /// Searches the sources of `target` in `library` of `copy` at once (as
    /// [`Sources::new`]); `listener` hears each change. From any thread: what it
    /// starts runs on the copy's runtime.
    pub fn new(
        copy: ServerCopy,
        library: &str,
        target: SourceTarget,
        listener: Arc<dyn SourcesListener>,
    ) -> Arc<SourcesHandle> {
        let runtime = copy.runtime();
        let (changed, mut changes) = mpsc::unbounded_channel::<()>();
        let sources = Arc::new(Sources::new(copy, library, target, move || {
            let _ = changed.send(());
        }));
        let weak = Arc::downgrade(&sources.shared);
        // Ends with the search: its listener, and so the channel's sender, go with it.
        let delivery = spawn(
            runtime.as_ref(),
            Box::pin(async move {
                while changes.recv().await.is_some() {
                    while changes.try_recv().is_ok() {}
                    let Some(shared) = weak.upgrade() else {
                        return;
                    };
                    let view = shared.view().without_browser();
                    drop(shared);
                    let _ = listener.on_change(view).await;
                }
            }),
        );
        Arc::new(SourcesHandle {
            sources: Mutex::new(Some(sources)),
            delivery,
            calls: Mutex::new(Vec::new()),
        })
    }

    fn sources(&self) -> Option<Arc<Sources>> {
        lock(&self.sources).clone()
    }

    /// Runs `work` on the copy's runtime and waits for its end, from any executor.
    /// The work stops with the handle ([`Self::stop`]) and when the app stops waiting.
    pub(super) async fn run<T, F>(
        &self,
        work: impl FnOnce(Arc<Sources>) -> F,
    ) -> Result<T, SourcesError>
    where
        T: Send + 'static,
        F: Future<Output = crate::Result<T>> + Send + 'static,
    {
        let sources = self.sources().ok_or(SourcesError::Stopped)?;
        let runtime = sources.shared.copy.runtime();
        let (done, answer) = oneshot::channel();
        let work = work(sources);
        let task = Arc::new(spawn(
            runtime.as_ref(),
            Box::pin(async move {
                let _ = done.send(work.await);
            }),
        ));
        let _stop = StopOnDrop(Arc::clone(&task));
        {
            let mut calls = lock(&self.calls);
            calls.retain(|call| !call.is_finished());
            calls.push(task);
        }
        // Stopped meanwhile: stop() took the search before stopping the calls.
        if self.sources().is_none() {
            return Err(SourcesError::Stopped);
        }
        Ok(answer.await.map_err(|_| SourcesError::Stopped)??)
    }
}

#[uniffi::export]
impl SourcesHandle {
    /// What the search found so far ([`Sources::view`]); empty once stopped.
    pub fn view(&self) -> SourcesView {
        self.sources()
            .map(|sources| sources.view().without_browser())
            .unwrap_or_default()
    }

    /// Searches again from scratch ([`Sources::search_again`]).
    pub fn search_again(&self) {
        if let Some(sources) = self.sources() {
            sources.search_again();
        }
    }

    /// Has the server read the sources again ([`Sources::refresh`]).
    pub fn refresh(&self) {
        if let Some(sources) = self.sources() {
            sources.refresh();
        }
    }

    /// Sets the viewer's order of quality classes ([`Sources::set_quality`]): the
    /// view's `best`, Play Best and Add Best follow it. The app sets it once made, and
    /// again when the viewer changes it while the screen is open.
    pub fn set_quality(&self, quality: QualityOrder) {
        if let Some(sources) = self.sources() {
            sources.set_quality(quality);
        }
    }

    /// The next results of a source ([`Sources::more`]).
    pub fn more(&self, source_id: String) {
        if let Some(sources) = self.sources() {
            sources.more(&source_id);
        }
    }

    /// Opens a result to play it now without keeping it ([`Sources::play_stream`]):
    /// the stream a player opens, or `None` with the result's action saying what it
    /// needs (a file chosen, or adding it to the library). `file` is the one chosen.
    pub async fn play(
        &self,
        key: String,
        file: Option<String>,
    ) -> Result<Option<SourceStream>, SourcesError> {
        self.run(move |sources| async move { sources.play_stream(&key, file.as_deref()).await })
            .await
    }

    /// Adds a result to the library in the background ([`Sources::add`]): its action,
    /// then its download and media follow in the view. `file` is the one chosen.
    pub fn add(&self, key: String, file: Option<String>) {
        if let Some(sources) = self.sources() {
            sources.add(&key, file.as_deref());
        }
    }

    /// Adds every file of a person's post without asking ([`Sources::add_all`]).
    pub fn add_all(&self, key: String) {
        if let Some(sources) = self.sources() {
            sources.add_all(&key);
        }
    }

    /// Adds the chosen files of a result, each its own download
    /// ([`Sources::add_files`]).
    pub fn add_files(&self, key: String, files: Vec<String>) {
        if let Some(sources) = self.sources() {
            sources.add_files(&key, &files);
        }
    }

    /// A season's search: adds files of a result, each to its episode
    /// ([`Sources::add_episodes`]).
    pub fn add_episodes(&self, key: String, files: Vec<String>) {
        if let Some(sources) = self.sources() {
            sources.add_episodes(&key, &files);
        }
    }

    /// Prepare, the user's choice on a result a service must fetch first
    /// ([`Sources::prepare`]): in the background; its progress follows in the view.
    pub fn prepare(&self, key: String) {
        if let Some(sources) = self.sources() {
            sources.prepare(&key);
        }
    }

    /// Puts a result back to Play and Add to Library ([`Sources::reset`]): Cancel, or
    /// Open in Browser once the app opened it.
    pub fn reset(&self, key: String) {
        if let Some(sources) = self.sources() {
            sources.reset(&key);
        }
    }

    /// Play Best ([`Sources::play_best_stream`]): the stream of the best result that
    /// plays, once every source answered; `None` when none does or the run was
    /// cancelled. The view's `best_run` follows it.
    pub async fn play_best(&self) -> Result<Option<SourceStream>, SourcesError> {
        self.run(|sources| async move { Ok(sources.play_best_stream().await) })
            .await
    }

    /// Add Best, in the background ([`Sources::add_best`]).
    pub fn add_best(&self) {
        if let Some(sources) = self.sources() {
            sources.add_best();
        }
    }

    /// Stops Play Best or Add Best ([`Sources::cancel_best`]).
    pub fn cancel_best(&self) {
        if let Some(sources) = self.sources() {
            sources.cancel_best();
        }
    }

    /// A result's small picture ([`Sources::thumb`]).
    pub async fn thumb(&self, key: String) -> Result<Vec<u8>, SourcesError> {
        self.run(move |sources| async move { sources.thumb(&key).await })
            .await
    }

    /// The pictures and videos of an album ([`Sources::album_previews`]).
    pub async fn album_previews(&self, key: String) -> Result<Vec<SourcePreview>, SourcesError> {
        self.run(move |sources| async move { sources.album_previews(&key).await })
            .await
    }

    /// A picture of a source, whole ([`Sources::preview_image`]).
    pub async fn preview_image(&self, preview: SourcePreview) -> Result<Vec<u8>, SourcesError> {
        self.run(move |sources| async move { sources.preview_image(&preview).await })
            .await
    }

    /// A picture of a source, small ([`Sources::preview_thumb`]).
    pub async fn preview_thumb(&self, preview: SourcePreview) -> Result<Vec<u8>, SourcesError> {
        self.run(move |sources| async move { sources.preview_thumb(&preview).await })
            .await
    }

    /// The URL a player opens for a video of a source ([`Sources::preview_url`]).
    pub async fn preview_url(&self, preview: SourcePreview) -> Result<String, SourcesError> {
        self.run(move |sources| async move { sources.preview_url(&preview).await })
            .await
    }

    /// Stops the search, everything under way and the listener ([`Sources::stop`]):
    /// the app leaves the screen. Calls after it do nothing; the async ones fail with
    /// [`SourcesError::Stopped`]. A download the server started goes on.
    pub fn stop(&self) {
        self.delivery.abort();
        if let Some(sources) = lock(&self.sources).take() {
            sources.stop();
        }
        for call in lock(&self.calls).drain(..) {
            call.abort();
        }
    }
}
