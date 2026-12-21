//! The server's video conversions as they go (the web app's `LibraryConvertStore`):
//! told by its `convert_progress` events, which the copy hands over
//! ([`MirrorEvent::Convert`]), and read from its list of plugin jobs.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use tokio::sync::broadcast::error::RecvError;

use crate::app::{ServerCopy, text};
use crate::error::{Error, ErrorKind, Result};
use crate::mirror::runtime::{Task, spawn};
use crate::mirror::{ConnectionState, MirrorEvent};
use crate::types::media::{ConvertMessage, Media};
use crate::types::plugin_convert_queue::{PluginConvertQueueItem, PluginConvertQueueStatus};
use rs_plugin_common_interfaces::video::{RsVideoTranscodeStatus, VideoConvertRequest};

/// Where a conversion stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConversionStatus {
    /// Waiting for the converter.
    Queued,
    /// The converter fetches the source.
    Downloading,
    /// The server's converter measures the quality to keep (a request's `vmaf`), before
    /// converting: `progress` is how far the measure is, from 0 again once converting.
    Measuring,
    Converting,
    Done,
    Failed,
    Canceled,
}

impl ConversionStatus {
    /// Whether it ended, well or not.
    pub fn ended(self) -> bool {
        matches!(
            self,
            ConversionStatus::Done | ConversionStatus::Failed | ConversionStatus::Canceled
        )
    }

    fn from_server(status: &RsVideoTranscodeStatus) -> Self {
        match status {
            RsVideoTranscodeStatus::Pending | RsVideoTranscodeStatus::Queued => Self::Queued,
            RsVideoTranscodeStatus::Downloading => Self::Downloading,
            RsVideoTranscodeStatus::Processing => Self::Converting,
            RsVideoTranscodeStatus::Completed => Self::Done,
            RsVideoTranscodeStatus::Failed => Self::Failed,
            RsVideoTranscodeStatus::Canceled => Self::Canceled,
        }
    }

    fn from_job(status: &PluginConvertQueueStatus) -> Self {
        match status {
            PluginConvertQueueStatus::Queued | PluginConvertQueueStatus::Submitted => Self::Queued,
            PluginConvertQueueStatus::Downloading => Self::Downloading,
            PluginConvertQueueStatus::Processing => Self::Converting,
            PluginConvertQueueStatus::Completed => Self::Done,
            PluginConvertQueueStatus::Failed => Self::Failed,
            PluginConvertQueueStatus::Canceled => Self::Canceled,
        }
    }
}

/// One conversion.
#[derive(Debug, Clone, PartialEq)]
pub struct Conversion {
    /// The request's id.
    pub id: String,
    pub library: String,
    /// The source, when known (started here, or a plugin's job).
    pub media: Option<String>,
    /// The new file's name.
    pub filename: String,
    pub status: ConversionStatus,
    /// From 0 to 1.
    pub progress: f64,
    /// Seconds left, when the converter says.
    pub remaining: Option<u64>,
    /// The new media, once done.
    pub converted: Option<String>,
    /// Why it failed, when the server says.
    pub error: Option<String>,
    /// On its end, the percent of the source's size it saved (negative when larger),
    /// when the server says: with [`ConversionStatus::Done`], or with
    /// [`ConversionStatus::Canceled`] when it saved less than the request's `min_gain`
    /// and the server kept only the source ([`Self::kept_source`]).
    pub gain: Option<f32>,
    pub request: Option<VideoConvertRequest>,
    /// Run by a plugin: the server lists it, and removing it cancels it there.
    pub plugin: bool,
}

impl Conversion {
    /// Where it stands, in a few words: "Waiting…", its step with how far it is and
    /// the time left when known ("Downloading · 12%", "Measuring quality · 30%",
    /// "Converting · 42% · 3:20 left"),
    /// "Done", "Failed: …", "Canceled".
    pub fn status_text(&self) -> String {
        match self.status {
            ConversionStatus::Queued => "Waiting…".to_owned(),
            ConversionStatus::Downloading => self.step_text("Downloading"),
            ConversionStatus::Measuring => self.step_text("Measuring quality"),
            ConversionStatus::Converting => self.step_text("Converting"),
            ConversionStatus::Done => match self.gain {
                Some(gain) => format!("Done · {}", super::gain_text(gain)),
                None => "Done".to_owned(),
            },
            ConversionStatus::Failed => match &self.error {
                Some(error) => format!("Failed: {error}"),
                None => "Failed".to_owned(),
            },
            ConversionStatus::Canceled => match self.gain.filter(|_| self.kept_source()) {
                Some(gain) => format!("Original kept · only {}", super::gain_text(gain)),
                None => "Canceled".to_owned(),
            },
        }
    }

    /// Whether the server ended it keeping only the source: it saved less than the
    /// request's `min_gain` (its `gain` says how much).
    pub fn kept_source(&self) -> bool {
        self.status == ConversionStatus::Canceled && self.gain.is_some()
    }

    /// "Converting", then its percent once it moved, then the time left when known.
    fn step_text(&self, step: &str) -> String {
        let mut line = step.to_owned();
        let percent = (self.progress * 100.0).floor() as u64;
        if percent > 0 {
            line.push_str(&format!(" · {percent}%"));
        }
        if let Some(left) = self.remaining.filter(|left| *left > 0) {
            line.push_str(&format!(" · {} left", text::duration(left)));
        }
        line
    }
}

/// The conversions of a server's libraries, in the order they started. Cheap to
/// clone; clones share them. The listener is called on the copy's runtime each time
/// they change; read [`Self::list`] again then.
#[derive(Clone)]
pub struct Conversions {
    shared: Arc<Shared>,
}

struct Shared {
    copy: ServerCopy,
    listener: Arc<dyn Fn() + Send + Sync>,
    list: Mutex<Vec<Conversion>>,
    follow: Mutex<Option<Task>>,
}

impl Drop for Shared {
    fn drop(&mut self) {
        if let Some(task) = lock(&self.follow).take() {
            task.abort();
        }
    }
}

impl Conversions {
    /// Follows the conversions of `copy`'s server: its events, and its plugin jobs,
    /// read each time it connects. `listener` is called on the copy's runtime.
    pub fn open(copy: ServerCopy, listener: impl Fn() + Send + Sync + 'static) -> Conversions {
        let conversions = Conversions {
            shared: Arc::new(Shared {
                copy,
                listener: Arc::new(listener),
                list: Mutex::default(),
                follow: Mutex::default(),
            }),
        };
        conversions.follow();
        if matches!(
            conversions.shared.copy.mirror().status().connection,
            ConnectionState::Connected
        ) {
            conversions.refresh();
        }
        conversions
    }

    /// Every conversion, in the order they started.
    pub fn list(&self) -> Vec<Conversion> {
        lock(&self.shared.list).clone()
    }

    /// The conversions not ended.
    pub fn active(&self) -> usize {
        (lock(&self.shared.list).iter())
            .filter(|c| !c.status.ended())
            .count()
    }

    /// The progress of those under way, on average, from 0 to 1: `None` when none
    /// is.
    pub fn progress(&self) -> Option<f64> {
        let list = lock(&self.shared.list);
        let active: Vec<f64> = (list.iter())
            .filter(|c| !c.status.ended())
            .map(|c| c.progress)
            .collect();
        (!active.is_empty()).then(|| active.iter().sum::<f64>() / active.len() as f64)
    }

    /// Has the server convert `media` of `library` with `request`, by its own
    /// converter or a video convert plugin (`plugin`). Listed at once, waiting. Needs
    /// the server, and the write role.
    pub async fn convert(
        &self,
        library: &str,
        media: &Media,
        request: VideoConvertRequest,
        plugin: Option<&str>,
    ) -> Result<()> {
        let api = (self.shared.copy.mirror())
            .library_api(library)
            .ok_or_else(not_connected)?;
        api.convert_media(&media.id, &request, plugin).await?;
        let extension = request.format.to_string();
        let filename = match media.name.rsplit_once('.') {
            Some((stem, _)) if !stem.is_empty() => format!("{stem}.{extension}"),
            _ => format!("{}.{extension}", media.name),
        };
        let conversion = Conversion {
            id: request.id.clone(),
            library: library.to_owned(),
            media: Some(media.id.clone()),
            filename,
            status: ConversionStatus::Queued,
            progress: 0.0,
            remaining: None,
            converted: None,
            error: None,
            gain: None,
            plugin: plugin.is_some(),
            request: Some(request),
        };
        self.shared.put(conversion, Keep::Ours);
        self.shared.tell();
        Ok(())
    }

    /// Reads the plugins' jobs of every library again.
    pub fn refresh(&self) {
        let weak = Arc::downgrade(&self.shared);
        let future = async move {
            let Some(shared) = weak.upgrade() else {
                return;
            };
            let Ok(libraries) = shared.copy.libraries().await else {
                return;
            };
            for library in libraries {
                if shared.copy.mirror().library_api(&library.id).is_none() {
                    return;
                }
                read_jobs(&shared, &library.id).await;
            }
        };
        spawn(self.shared.copy.runtime().as_ref(), Box::pin(future));
    }

    /// Cancels a conversion under way ([`crate::LibraryApi::cancel_convert`]; a
    /// plugin's on a server older than the cancel, by removing its job): it stays in
    /// the list, `Canceled`. One that ended is removed from the list, and a plugin's
    /// from the server too. One the server no longer has is forgotten.
    pub async fn remove(&self, id: &str) -> Result<()> {
        let Some(conversion) = (lock(&self.shared.list).iter())
            .find(|c| c.id == id)
            .cloned()
        else {
            return Ok(());
        };
        if !conversion.status.ended() {
            let api = (self.shared.copy.mirror())
                .library_api(&conversion.library)
                .ok_or_else(not_connected)?;
            let mut cancelled = api.cancel_convert(id).await;
            if conversion.plugin && is_not_found(&cancelled) {
                cancelled = api.remove_video_convert_job(id).await;
            }
            match cancelled {
                Ok(()) => {
                    if let Some(known) = lock(&self.shared.list).iter_mut().find(|c| c.id == id) {
                        known.status = ConversionStatus::Canceled;
                        known.remaining = None;
                    }
                    self.shared.tell();
                    return Ok(());
                }
                // Gone from the server: forgotten below.
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        } else if conversion.plugin {
            let api = (self.shared.copy.mirror())
                .library_api(&conversion.library)
                .ok_or_else(not_connected)?;
            match api.remove_video_convert_job(id).await {
                Err(error) if error.kind() != ErrorKind::NotFound => return Err(error),
                _ => {}
            }
        }
        lock(&self.shared.list).retain(|c| c.id != id);
        self.shared.tell();
        Ok(())
    }

    /// Removes every ended conversion (the web app's "Clear finished"). The first
    /// error is returned once the others are removed.
    pub async fn clear_ended(&self) -> Result<()> {
        let ended: Vec<String> = (lock(&self.shared.list).iter())
            .filter(|c| c.status.ended())
            .map(|c| c.id.clone())
            .collect();
        let mut first_error = None;
        for id in ended {
            if let Err(error) = self.remove(&id).await {
                first_error.get_or_insert(error);
            }
        }
        first_error.map_or(Ok(()), Err)
    }

    /// Applies the copy's convert events, and reads the jobs again at each connection.
    fn follow(&self) {
        let mut events = self.shared.copy.mirror().subscribe();
        let weak: Weak<Shared> = Arc::downgrade(&self.shared);
        let future = async move {
            loop {
                let event = events.recv().await;
                let Some(shared) = weak.upgrade() else {
                    return;
                };
                match event {
                    Ok(MirrorEvent::Convert(message)) => {
                        let conversion = event_conversion(*message);
                        // An event never says why it failed: a plugin's job does.
                        let failed = (conversion.status == ConversionStatus::Failed)
                            .then(|| conversion.library.clone());
                        shared.put(conversion, Keep::Theirs);
                        shared.tell();
                        if let Some(library) = failed {
                            read_jobs(&shared, &library).await;
                        }
                    }
                    Ok(MirrorEvent::Connection(ConnectionState::Connected))
                    | Err(RecvError::Lagged(_)) => Conversions { shared }.refresh(),
                    Ok(_) => {}
                    Err(RecvError::Closed) => return,
                }
            }
        };
        let task = spawn(self.shared.copy.runtime().as_ref(), Box::pin(future));
        *lock(&self.shared.follow) = Some(task);
    }
}

/// Whose name and source win when a conversion is listed again.
enum Keep {
    /// Started here: our name (an encrypted library's server names it encrypted).
    Ours,
    /// From the server: the name and source known here stay.
    Theirs,
}

impl Shared {
    fn put(&self, conversion: Conversion, keep: Keep) {
        let mut list = lock(&self.list);
        match list.iter_mut().find(|c| c.id == conversion.id) {
            Some(known) => {
                let (filename, media, request, plugin, error) = (
                    known.filename.clone(),
                    known.media.clone(),
                    known.request.clone(),
                    known.plugin,
                    known.error.clone(),
                );
                *known = conversion;
                if matches!(keep, Keep::Theirs) {
                    if !filename.is_empty() {
                        known.filename = filename;
                    }
                    known.media = known.media.take().or(media);
                    known.request = known.request.take().or(request);
                    known.plugin |= plugin;
                    // An event says no error: the one read from the jobs stays.
                    if known.status == ConversionStatus::Failed {
                        known.error = known.error.take().or(error);
                    }
                }
            }
            None => list.push(conversion),
        }
    }

    /// Tells the listener on the copy's runtime, never inside the app's own call.
    fn tell(&self) {
        let listener = Arc::clone(&self.listener);
        spawn(
            self.copy.runtime().as_ref(),
            Box::pin(async move { listener() }),
        );
    }
}

/// Reads a library's plugin jobs again, and tells when it could.
async fn read_jobs(shared: &Shared, library: &str) {
    let Some(api) = shared.copy.mirror().library_api(library) else {
        return;
    };
    // A library without plugins, or that the user cannot read, has none.
    let Ok(jobs) = api.video_convert_jobs().await else {
        return;
    };
    for job in jobs {
        shared.put(job_conversion(job), Keep::Theirs);
    }
    shared.tell();
}

fn event_conversion(message: ConvertMessage) -> Conversion {
    let progress = message.progress;
    let status = ConversionStatus::from_server(&progress.status);
    let status = if progress.done && !status.ended() {
        ConversionStatus::Done
    } else if progress.measuring && status == ConversionStatus::Converting {
        ConversionStatus::Measuring
    } else {
        status
    };
    Conversion {
        id: progress.id,
        library: message.library,
        media: None,
        filename: progress.filename,
        status,
        progress: progress.percent.clamp(0.0, 1.0),
        remaining: progress.remaining_secondes,
        converted: progress.converted_id,
        error: None,
        gain: progress.gain,
        request: progress.request,
        plugin: false,
    }
}

fn job_conversion(job: PluginConvertQueueItem) -> Conversion {
    Conversion {
        id: job.id,
        library: job.library_id,
        media: Some(job.media_id),
        filename: job.filename,
        status: ConversionStatus::from_job(&job.status),
        progress: job.progress.clamp(0.0, 1.0),
        remaining: None,
        converted: job.converted_id,
        error: job.error,
        gain: None,
        request: Some(job.request),
        plugin: true,
    }
}

fn not_connected() -> Error {
    Error::Network {
        message: "Connect to the server to convert videos.".to_owned(),
        path: None,
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn is_not_found(result: &Result<()>) -> bool {
    matches!(result, Err(error) if error.kind() == ErrorKind::NotFound)
}
