//! What a source waits for before it reads, and the user's choice then (redseat_rust
//! #108): a service must fetch it first (`requireAdd`), or a person must act first
//! (`requireUser`: an anti-bot check, or only the user's own browser can get it).
//!
//! - [`choice`]: what the user can do about a request waiting for them, in the apps'
//!   wording ([`SourceChoice`]): Prepare, Open in Browser, Verify (the check's page
//!   and the domain to store the browser's session under, see
//!   [`blockers`](crate::app::blockers)), Play Another Source, Cancel. The sources screen shows it on a result
//!   ([`SourceAction::Choice`](crate::app::sources::SourceAction::Choice)), a media's
//!   page before playing a virtual library's media ([`ReadyCheck`]).
//! - [`ReadyCheck`] (with `mirror`): a media's readiness before it plays, asked of the
//!   server (`GET .../medias/:id/readiness`; a read's 409 says the same), Prepare (the
//!   add flow with the media as `mediaRef`), and its progress from the server's
//!   `request_processing` events until the media reads.
//!
//! The app draws the choice and does what only it can: open a URL in the browser,
//! pass a check there and hand over its cookies and user agent
//! ([`SiteCheck::session`](crate::app::blockers::SiteCheck::session), stored with
//! `set_site_session`, then the request processed again: [`ReadyCheck::store_session`]
//! does both for a media), play another source (its Play Best of the title's
//! sources), close the dialog.
//! Playing another source only plays: the media's stored link stays.

use crate::types::request_processing::{MediaReadiness, RsRequestProcessing};
use rs_plugin_common_interfaces::request::{RsProcessingStatus, RsRequest, RsRequestStatus};
use rs_plugin_common_interfaces::request::{RsRequireUser, RsUserAction};

#[cfg(all(feature = "uniffi", feature = "mirror", not(target_arch = "wasm32")))]
mod handle;
#[cfg(test)]
mod tests;

#[cfg(all(feature = "uniffi", feature = "mirror", not(target_arch = "wasm32")))]
pub use handle::{ReadyHandle, ReadyListener};

/// What the user can do about a source waiting for them: a dialog's title, why, and
/// its buttons in order.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct SourceChoice {
    /// "This source needs preparing".
    pub title: String,
    /// Why, and what each choice does.
    pub message: String,
    /// The buttons, in order; the last one is Cancel.
    pub options: Vec<ChoiceOption>,
}

/// A button of a [`SourceChoice`].
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct ChoiceOption {
    pub action: ChoiceAction,
    /// "Prepare", "Open in Browser", "Verify", "Play Another Source", "Cancel".
    pub label: String,
    /// Shown but not usable (a Verify whose site the server can't keep a session
    /// for): `note` says why.
    pub available: bool,
    /// [`CHECK_UNUSABLE`].
    pub note: Option<String>,
}

/// What a button of a [`SourceChoice`] does.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum ChoiceAction {
    /// A service fetches it first (`requireAdd`): the server's add flow, with its
    /// progress ([`ReadyCheck::prepare`], `Sources::prepare`).
    Prepare,
    /// Only the user's own browser can get the file: the app opens `url` there. The
    /// source stops there (the user, or the browser extension, adds the file).
    OpenInBrowser {
        url: String,
    },
    /// An anti-bot check on the site of `url`, solved through the server: the app
    /// opens `url` in a browser, the user passes the check, and the browser's session
    /// is stored under `domain` (exactly as the server matches it;
    /// [`SiteCheck`](crate::app::blockers::SiteCheck) makes it). Then the request is
    /// processed again (the server answers it at once while the check waits). `domain`
    /// is empty when the option isn't `available`.
    Verify {
        url: String,
        domain: String,
    },
    /// Plays another of the title's sources: the app's Play Best. Only plays: a
    /// media's stored link stays.
    PlayAnother,
    Cancel,
}

pub const PREPARE: &str = "Prepare";
pub const OPEN_IN_BROWSER: &str = "Open in Browser";
pub const VERIFY: &str = "Verify";
pub const PLAY_ANOTHER: &str = "Play Another Source";
pub const CANCEL: &str = "Cancel";
/// Formerly Verify's note, before the server kept sessions per site.
pub const NOT_AVAILABLE_YET: &str = "Not available yet";
/// Verify's note when the server can't keep a session for the check's site (its
/// address isn't an http(s) URL of a domain).
pub const CHECK_UNUSABLE: &str = "The check's address can't be used";
/// Verify's note in an app without a browser to pass the check in (the UniFFI
/// handles: the TV app).
pub const CHECK_ELSEWHERE: &str = "Pass the check in the desktop app";

impl SourceChoice {
    /// For an app without a browser: Verify shown but not usable, [`CHECK_ELSEWHERE`]
    /// (unless it isn't already).
    pub fn without_browser(mut self) -> Self {
        for option in &mut self.options {
            if matches!(option.action, ChoiceAction::Verify { .. }) && option.available {
                option.available = false;
                option.note = Some(CHECK_ELSEWHERE.to_owned());
            }
        }
        self
    }
}

/// Whether a request waits for the user's choice before it reads: `requireAdd` or
/// `requireUser`.
pub fn waits(request: &RsRequest) -> bool {
    matches!(
        request.status,
        RsRequestStatus::RequireAdd | RsRequestStatus::RequireUser
    )
}

/// What the user can do about `request`, when it waits for them ([`waits`]); `None`
/// otherwise. `play_another` offers Play Another Source (a title whose sources can be
/// searched and played).
pub fn choice(request: &RsRequest, play_another: bool) -> Option<SourceChoice> {
    let option = |action: ChoiceAction, label: &str| ChoiceOption {
        action,
        label: label.to_owned(),
        available: true,
        note: None,
    };
    let (title, message, first) = match request.status {
        RsRequestStatus::RequireAdd => {
            let service = request.plugin_name.as_deref().unwrap_or("The server");
            (
                "This source needs preparing".to_owned(),
                format!(
                    "{service} must fetch it first. It can take a while, and may use a slot \
                     of your account."
                ),
                Some(option(ChoiceAction::Prepare, PREPARE)),
            )
        }
        RsRequestStatus::RequireUser => match &request.require_user {
            Some(RsRequireUser {
                action: RsUserAction::Browser,
                url,
            }) => (
                "Open it in your browser".to_owned(),
                "Only your own browser can get this file: the site wants you signed in, or \
                 blocks servers."
                    .to_owned(),
                Some(option(
                    ChoiceAction::OpenInBrowser { url: url.clone() },
                    OPEN_IN_BROWSER,
                )),
            ),
            Some(RsRequireUser {
                action: RsUserAction::Verify,
                url,
            }) => (
                "The site wants a check".to_owned(),
                "The site asks for an anti-bot check before your server can read this source. \
                 Pass it in the window Verify opens: your server keeps what the browser got."
                    .to_owned(),
                Some(match crate::app::blockers::check_domain(url) {
                    Some(domain) => option(
                        ChoiceAction::Verify {
                            url: url.clone(),
                            domain,
                        },
                        VERIFY,
                    ),
                    None => ChoiceOption {
                        note: Some(CHECK_UNUSABLE.to_owned()),
                        available: false,
                        ..option(
                            ChoiceAction::Verify {
                                url: url.clone(),
                                domain: String::new(),
                            },
                            VERIFY,
                        )
                    },
                }),
            ),
            None => (
                "This source needs you".to_owned(),
                "A person must act on this source before it reads.".to_owned(),
                None,
            ),
        },
        _ => return None,
    };
    let mut options: Vec<ChoiceOption> = first.into_iter().collect();
    if play_another {
        options.push(option(ChoiceAction::PlayAnother, PLAY_ANOTHER));
    }
    options.push(option(ChoiceAction::Cancel, CANCEL));
    Some(SourceChoice {
        title,
        message,
        options,
    })
}

/// How far a preparation is (the server's add of a source, `request_processing`).
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct PrepareProgress {
    /// From 0 to 100.
    pub percent: u32,
    /// "Waiting to start…", "Preparing… 42%", "Paused at 42%", "Ready".
    pub status: String,
    /// When it should be ready, in Unix milliseconds, when the service says.
    pub eta: Option<i64>,
}

impl PrepareProgress {
    pub fn of(processing: &RsRequestProcessing) -> Self {
        let percent = processing.progress.min(100);
        let status = match processing.status {
            RsProcessingStatus::Pending => "Waiting to start…".to_owned(),
            RsProcessingStatus::Processing => format!("Preparing… {percent}%"),
            RsProcessingStatus::Paused => format!("Paused at {percent}%"),
            RsProcessingStatus::Finished => "Ready".to_owned(),
            RsProcessingStatus::Error => failed(processing),
        };
        PrepareProgress {
            percent,
            status,
            eta: processing.eta,
        }
    }
}

/// Why a preparation failed, as the app shows it.
fn failed(processing: &RsRequestProcessing) -> String {
    match processing.error.as_deref().filter(|e| !e.is_empty()) {
        Some(error) => format!("The preparation failed: {error}"),
        None => "The preparation failed.".to_owned(),
    }
}

/// Where a media stands before it plays ([`ReadyCheck`]).
#[derive(Debug, Clone, PartialEq, Default)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum PlayReadiness {
    /// Asking the server.
    #[default]
    Checking,
    /// It plays: the player gets the file's URL as for any media.
    Ready,
    /// It waits for the user: the choice to show.
    Choice(SourceChoice),
    /// Being prepared: the progress to show; it plays once ready.
    Preparing(PrepareProgress),
    /// What went wrong (the server could not be asked, the preparation failed).
    Failed(String),
}

impl PlayReadiness {
    /// For an app without a browser ([`SourceChoice::without_browser`]).
    pub fn without_browser(self) -> Self {
        match self {
            PlayReadiness::Choice(choice) => PlayReadiness::Choice(choice.without_browser()),
            other => other,
        }
    }

    /// The server's answer as the app shows it. `play_another` offers Play Another
    /// Source in a choice.
    pub fn of(readiness: &MediaReadiness, play_another: bool) -> Self {
        match readiness {
            MediaReadiness::Ready => PlayReadiness::Ready,
            MediaReadiness::RequireAdd { request } | MediaReadiness::RequireUser { request } => {
                match choice(request, play_another) {
                    Some(choice) => PlayReadiness::Choice(choice),
                    None => PlayReadiness::Ready,
                }
            }
            MediaReadiness::Preparing { processing } => preparing(processing),
        }
    }
}

/// A preparation under way, or its failure.
fn preparing(processing: &RsRequestProcessing) -> PlayReadiness {
    match processing.status {
        RsProcessingStatus::Error => PlayReadiness::Failed(failed(processing)),
        _ => PlayReadiness::Preparing(PrepareProgress::of(processing)),
    }
}

#[cfg(feature = "mirror")]
pub use check::ReadyCheck;

#[cfg(feature = "mirror")]
mod check {
    use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

    use tokio::sync::broadcast::error::RecvError;

    use super::{ChoiceAction, PlayReadiness, PrepareProgress, preparing};
    use crate::LibraryApi;
    use crate::app::ServerCopy;
    use crate::error::{Error, Result};
    use crate::mirror::runtime::{Task, spawn};
    use crate::mirror::{ConnectionState, MirrorEvent};
    use crate::types::ElementAction;
    use crate::types::blocker::SiteSession;
    use crate::types::request_processing::{MediaReadiness, RequestProcessingMessage};

    /// A media's readiness before it plays, kept up to date: ask it ([`Self::check`]),
    /// show [`Self::view`], prepare it when the user chooses ([`Self::prepare`]); its
    /// progress follows the server's events, and once prepared it is asked again
    /// (ready: the app plays). Only a virtual library's media can be other than ready:
    /// another is [`PlayReadiness::Ready`] without asking. Dropping it (or
    /// [`Self::stop`]) stops following.
    pub struct ReadyCheck {
        shared: Arc<Shared>,
    }

    struct Shared {
        copy: ServerCopy,
        library: String,
        media: String,
        play_another: bool,
        listener: Arc<dyn Fn() + Send + Sync>,
        state: Mutex<State>,
    }

    #[derive(Default)]
    struct State {
        view: PlayReadiness,
        /// What Prepare sends: the request the server said waits (`requireAdd`).
        waiting: Option<MediaReadiness>,
        follow: Option<Task>,
        /// Bumped by each check: an older answer lands nowhere.
        generation: u64,
    }

    impl Drop for Shared {
        fn drop(&mut self) {
            if let Some(task) = lock(&self.state).follow.take() {
                task.abort();
            }
        }
    }

    impl ReadyCheck {
        /// Follows the readiness of `media` in `library`; `listener` is told each
        /// change, on the copy's runtime. `play_another` offers Play Another Source in
        /// a choice (the title's sources can be searched). Nothing is asked until
        /// [`Self::check`].
        pub fn new(
            copy: ServerCopy,
            library: &str,
            media: &str,
            play_another: bool,
            listener: impl Fn() + Send + Sync + 'static,
        ) -> ReadyCheck {
            let check = ReadyCheck {
                shared: Arc::new(Shared {
                    copy,
                    library: library.to_owned(),
                    media: media.to_owned(),
                    play_another,
                    listener: Arc::new(listener),
                    state: Mutex::default(),
                }),
            };
            check.follow();
            check
        }

        /// Where the media stands, as last known.
        pub fn view(&self) -> PlayReadiness {
            lock(&self.shared.state).view.clone()
        }

        /// Asks whether the media plays now (starting nothing): the new view.
        pub async fn check(&self) -> PlayReadiness {
            self.shared.check().await
        }

        /// Prepare, the user's choice on a source a service must fetch first: the
        /// server's add flow for the media's source (`mediaRef`). Its progress then
        /// follows; once done the media is asked again. Does nothing unless the view
        /// offers Prepare. The new view.
        pub async fn prepare(&self) -> PlayReadiness {
            let shared = &self.shared;
            let request = {
                let state = lock(&shared.state);
                let offered = matches!(&state.view, PlayReadiness::Choice(choice)
                    if choice.options.iter().any(|o| o.action == ChoiceAction::Prepare));
                match (&state.waiting, offered) {
                    (Some(MediaReadiness::RequireAdd { request }), true) => request.clone(),
                    _ => return state.view.clone(),
                }
            };
            shared.set(PlayReadiness::Preparing(PrepareProgress {
                percent: 0,
                status: "Waiting to start…".to_owned(),
                eta: None,
            }));
            let added = async {
                shared
                    .api()?
                    .add_request(&request, Some(&shared.media))
                    .await
            }
            .await;
            match added {
                // A later event may already have moved it on: only a view still at the
                // start takes the answer.
                Ok(processing) => {
                    let mut state = lock(&shared.state);
                    if let PlayReadiness::Preparing(progress) = &state.view
                        && progress.percent == 0
                    {
                        state.view = preparing(&processing);
                    }
                    state.waiting = None;
                }
                Err(error) => shared.set(PlayReadiness::Failed(error.to_string())),
            }
            shared.tell();
            self.view()
        }

        /// Verify, once the user passed the check in a browser: stores the session made
        /// of it ([`SiteCheck::session`](crate::app::blockers::SiteCheck::session),
        /// the choice's `domain`), then asks again whether the media plays (the server
        /// processes its request again). A failure to store it (not an admin, the server
        /// refused the session) is [`PlayReadiness::Failed`]. The new view.
        pub async fn store_session(&self, session: &SiteSession) -> PlayReadiness {
            let shared = &self.shared;
            let stored = async {
                let api = shared.copy.api().ok_or_else(|| Error::Network {
                    message: "Connect to the server to play this file.".to_owned(),
                    path: None,
                })?;
                api.set_site_session(session).await
            }
            .await;
            match stored {
                Ok(_) => shared.check().await,
                Err(error) => {
                    let failure = crate::app::blockers::session_failure("save the check", &error);
                    {
                        // Over any check under way, as a newer answer.
                        let mut state = lock(&shared.state);
                        state.generation += 1;
                        state.waiting = None;
                    }
                    shared.set(PlayReadiness::Failed(failure));
                    self.view()
                }
            }
        }

        /// Stops following the server's events (a foreign app cannot count on a drop).
        pub fn stop(&self) {
            if let Some(task) = lock(&self.shared.state).follow.take() {
                task.abort();
            }
        }

        /// Follows the preparations of the media from the copy's events.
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
                        Ok(MirrorEvent::RequestProcessing(message)) => {
                            if shared.processed(&message) {
                                shared.check().await;
                            }
                        }
                        // Events may have been missed (a preparation ended meanwhile):
                        // a preparation followed is asked again.
                        Ok(MirrorEvent::Connection(ConnectionState::Connected))
                        | Err(RecvError::Lagged(_)) => {
                            let preparing =
                                matches!(lock(&shared.state).view, PlayReadiness::Preparing(_));
                            if preparing {
                                shared.check().await;
                            }
                        }
                        Ok(_) => {}
                        Err(RecvError::Closed) => return,
                    }
                }
            };
            let task = spawn(self.shared.copy.runtime().as_ref(), Box::pin(future));
            lock(&self.shared.state).follow = Some(task);
        }
    }

    impl Shared {
        fn api(&self) -> Result<LibraryApi> {
            (self.copy.mirror().library_api(&self.library)).ok_or_else(|| Error::Network {
                message: "Connect to the server to play this file.".to_owned(),
                path: None,
            })
        }

        async fn check(&self) -> PlayReadiness {
            let generation = {
                let mut state = lock(&self.state);
                state.generation += 1;
                state.generation
            };
            let answer = self.ask().await;
            {
                let mut state = lock(&self.state);
                if state.generation != generation {
                    return state.view.clone();
                }
                match answer {
                    Ok(readiness) => {
                        state.view = PlayReadiness::of(&readiness, self.play_another);
                        state.waiting = Some(readiness);
                    }
                    Err(error) => {
                        state.view = PlayReadiness::Failed(error.to_string());
                        state.waiting = None;
                    }
                }
            }
            self.tell();
            lock(&self.state).view.clone()
        }

        /// The server's answer; a media of a library known not to be virtual is ready
        /// without asking.
        async fn ask(&self) -> Result<MediaReadiness> {
            let library = self.copy.mirror().library(&self.library).await?;
            if library.is_some_and(|library| !library.is_virtual()) {
                return Ok(MediaReadiness::Ready);
            }
            self.api()?.media_readiness(&self.media).await
        }

        /// Applies the preparations of the media an event tells: whether one ended
        /// (the media is asked again).
        fn processed(&self, message: &RequestProcessingMessage) -> bool {
            if message.library != self.library {
                return false;
            }
            let mut ended = false;
            let mut changed = false;
            {
                let mut state = lock(&self.state);
                for item in &message.processings {
                    if item.processing.media_ref.as_deref() != Some(self.media.as_str()) {
                        continue;
                    }
                    match item.action {
                        ElementAction::Deleted => ended = true,
                        ElementAction::Added | ElementAction::Updated => {
                            state.view = preparing(&item.processing);
                            state.waiting = None;
                            changed = true;
                        }
                    }
                }
            }
            if changed && !ended {
                self.tell();
            }
            ended
        }

        fn set(&self, view: PlayReadiness) {
            lock(&self.state).view = view;
            self.tell();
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

    fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
        mutex.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
