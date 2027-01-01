//! The user's Redseat account, as every app shows it: signed in or out, the Google
//! sign-in under way, an offline start, the user's servers.
//!
//! [`Account`] holds the state and runs the actions, as async methods the app awaits
//! on its own executor (it starts no task and no runtime): [`Account::restore`] at
//! startup, [`Account::sign_in_google`] (feature `desktop-auth`, native) or
//! [`Account::sign_in_with_id_token`] (a Google ID token the host got itself, the
//! web's), [`Account::cancel`], [`Account::sign_out`], [`Account::reload_servers`] and
//! [`Account::reconnect`] (offline, try the cloud again). The app reads [`Account::phase`]
//! and [`Account::servers`] again when its listener is told an [`AccountChange`].
//!
//! - **Restore**: the saved token is checked with the cloud. Known: signed in, then the
//!   servers are listed. Unknown to the cloud: the token is forgotten and the user signs
//!   in again ([`text::SESSION_EXPIRED`]). Cloud unreachable with a user known from the
//!   last run ([`Remembered`], which the app keeps): signed in offline, on the servers
//!   last listed, so the local copies work; [`Account::reconnect`] tries again. Cloud
//!   unreachable without one: [`Phase::Failed`], with Retry ([`Account::restore`]) and
//!   Sign in again ([`Account::sign_out`]).
//! - **Token**: saved in the app's [`TokenStore`] once signed in, forgotten at sign-out
//!   or when expired, and kept in step with [`Account::token_source`], the source the
//!   app's server connections get their tokens from
//!   (`RedseatClient::connect_http_with`). The store's calls are short (the OS
//!   credential store, a file) and run inline in the actions.
//! - **Servers**: listed after each sign-in or restore. A listing that fails falls back
//!   to the servers last listed ([`Servers::Listed`] with `stale`); a 401 means the
//!   session ended: signed out, [`text::SESSION_EXPIRED`].
//!
//! An action replaced by a newer one (a sign-out during a restore, a cancel) leaves
//! the state to the newer one. An action's future dropped before it ends leaves the
//! user signed out, without a message, when it was the last one.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde::{Deserialize, Serialize};

use crate::app::TokenStore;
use crate::app::devices::ThisDevice;
use crate::app::page_capture::PageParsers;
use crate::app::text;
use crate::client::CloudTokenSource;
use crate::cloud::{
    CloudClient, CloudServer, CloudSession, CloudUser, Device, PinnedTab, StoredPageParsers,
    TabToPin,
};
use crate::error::{Error, ErrorKind, Result};

#[cfg(all(feature = "desktop-auth", not(target_arch = "wasm32")))]
use crate::google::{GoogleDesktopConfig, GoogleSignIn, SignInCanceller};

/// Where the user is with their account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Phase {
    /// The saved session is not read yet, or is being checked with the cloud.
    Restoring,
    /// Signed out. `notice` says why, without fault (the session expired), `error` why
    /// the last sign-in failed.
    Out {
        notice: Option<String>,
        error: Option<String>,
    },
    /// A Google sign-in is starting: its loopback listener, then the browser.
    Starting,
    /// Waiting for the user in the browser at `url`. `browser_failed`: the browser did
    /// not open, the user opens `url` themselves.
    Google { url: String, browser_failed: bool },
    /// The Google ID token is being exchanged for a cloud session.
    Exchanging,
    /// Signed in. `offline`: the cloud could not be reached at startup, and the user is
    /// the one known from the last run; `session.expires_at` is 0 then.
    In {
        session: CloudSession,
        offline: bool,
    },
    /// The saved session could not be checked, and no user is known to start offline
    /// with: Retry ([`Account::restore`]) or Sign in again ([`Account::sign_out`]).
    Failed(String),
}

impl Phase {
    /// Signed out, saying nothing.
    pub fn out() -> Phase {
        Phase::Out {
            notice: None,
            error: None,
        }
    }

    /// Whether a sign-in is under way: what [`Account::cancel`] stops.
    pub fn signing_in(&self) -> bool {
        matches!(
            self,
            Phase::Starting | Phase::Google { .. } | Phase::Exchanging
        )
    }
}

/// The user's servers, as the cloud lists them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Servers {
    /// Not signed in.
    #[default]
    None,
    /// The first listing of this session is under way.
    Loading,
    /// The servers. `stale`: the cloud could not list them (offline...), these are the
    /// ones last listed, and why.
    Listed {
        servers: Vec<CloudServer>,
        stale: Option<String>,
    },
    /// The cloud could not list them, and none are known from before.
    Failed(String),
}

impl Servers {
    /// The servers listed, empty when none are.
    pub fn list(&self) -> &[CloudServer] {
        match self {
            Servers::Listed { servers, .. } => servers,
            _ => &[],
        }
    }
}

/// What the app keeps between runs for an offline start: the last user signed in and
/// the servers last listed. Given to [`Account::new`]; read again with
/// [`Account::remembered`] when told [`AccountChange::Remembered`]. Another user signing
/// in replaces the servers too.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Remembered {
    pub user: Option<CloudUser>,
    #[serde(default)]
    pub servers: Vec<CloudServer>,
}

/// What changed: read it again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AccountChange {
    /// [`Account::phase`] (and [`Account::warning`]).
    Phase,
    /// [`Account::servers`].
    Servers,
    /// [`Account::remembered`]: the app saves it.
    Remembered,
}

/// The listener of an [`Account`]: told each change, on the thread of the action
/// that made it, sometimes inside the app's own call ([`Account::cancel`],
/// [`Account::sign_out`], a dropped action). Never called with a lock held: it may
/// read the account, but should only schedule the screen's update (a GPUI view
/// notified from a task, an Exact topic announced), not draw.
#[cfg(not(target_arch = "wasm32"))]
pub trait OnAccountChange: Fn(AccountChange) + Send + Sync + 'static {}
#[cfg(not(target_arch = "wasm32"))]
impl<T: Fn(AccountChange) + Send + Sync + 'static> OnAccountChange for T {}

/// The listener of an [`Account`]: told each change (see the native docs).
#[cfg(target_arch = "wasm32")]
pub trait OnAccountChange: Fn(AccountChange) + 'static {}
#[cfg(target_arch = "wasm32")]
impl<T: Fn(AccountChange) + 'static> OnAccountChange for T {}

#[cfg(not(target_arch = "wasm32"))]
type Listener = Arc<dyn Fn(AccountChange) + Send + Sync>;
#[cfg(target_arch = "wasm32")]
type Listener = Arc<dyn Fn(AccountChange)>;

/// The name an app shows for `user`: their name, else their email, else their id.
pub fn display_name(user: &CloudUser) -> String {
    let given = |value: &Option<String>| {
        (value.as_deref().map(str::trim))
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };
    (given(&user.name))
        .or_else(|| given(&user.email))
        .unwrap_or_else(|| user.id.clone())
}

/// The Google "Desktop app" client of a build, from the JSON the build embedded
/// (`option_env!("REDSEAT_GOOGLE_CLIENT_JSON")` in both apps), or why there is none,
/// worded for the sign-in screen. For [`Account::with_google`].
#[cfg(all(feature = "desktop-auth", not(target_arch = "wasm32")))]
pub fn google_config(json: Option<&str>) -> Result<GoogleDesktopConfig, String> {
    let json = json.ok_or_else(|| text::GOOGLE_NOT_CONFIGURED.to_owned())?;
    GoogleDesktopConfig::from_json(json).map_err(|error| text::google_client_invalid(&error))
}

/// The user's account. Cheap to clone; clones share it.
#[derive(Clone)]
pub struct Account {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Account {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Account").finish_non_exhaustive()
    }
}

struct Inner {
    cloud: CloudClient,
    store: Arc<dyn TokenStore>,
    tokens: Arc<CloudTokenSource>,
    state: Mutex<State>,
    /// Held while the token store is written with the epoch checked or raised: a
    /// sign-in replaced by a sign-out then never saves its token after the clear.
    persist: Mutex<()>,
    listener: Listener,
}

struct State {
    phase: Phase,
    servers: Servers,
    remembered: Remembered,
    /// The session token known: signed in, or saved but not checked ([`Phase::Failed`]).
    token: Option<String>,
    /// Raised by each action that replaces the others: an older one sets nothing.
    epoch: u64,
    /// Raised by each listing: an older one sets nothing.
    listing: u64,
    warning: Option<String>,
    device: Option<ThisDevice>,
    #[cfg(all(feature = "desktop-auth", not(target_arch = "wasm32")))]
    google: std::result::Result<GoogleDesktopConfig, String>,
    #[cfg(all(feature = "desktop-auth", not(target_arch = "wasm32")))]
    canceller: Option<SignInCanceller>,
}

impl State {
    fn set_phase(&mut self, phase: Phase, changes: &mut Vec<AccountChange>) {
        if self.phase != phase {
            self.phase = phase;
            changes.push(AccountChange::Phase);
        }
    }

    fn set_servers(&mut self, servers: Servers, changes: &mut Vec<AccountChange>) {
        if self.servers != servers {
            self.servers = servers;
            changes.push(AccountChange::Servers);
        }
    }

    /// Starts an action that replaces the others: a sign-in waiting in the browser
    /// stops.
    fn begin(&mut self) -> u64 {
        self.epoch += 1;
        #[cfg(all(feature = "desktop-auth", not(target_arch = "wasm32")))]
        if let Some(canceller) = self.canceller.take() {
            canceller.cancel();
        }
        self.epoch
    }

    /// `user` is signed in: the remembered user, and their servers when another user
    /// was remembered.
    fn remember_user(&mut self, user: &CloudUser, changes: &mut Vec<AccountChange>) {
        let same = self.remembered.user.as_ref().map(|known| &known.id) == Some(&user.id);
        if !same && !self.remembered.servers.is_empty() {
            self.remembered.servers.clear();
            changes.push(AccountChange::Remembered);
        }
        if self.remembered.user.as_ref() != Some(user) {
            self.remembered.user = Some(user.clone());
            changes.push(AccountChange::Remembered);
        }
    }

    /// Signed out with `notice`: the token forgotten here (the store is the caller's).
    fn sign_out(&mut self, notice: Option<String>, changes: &mut Vec<AccountChange>) {
        self.token = None;
        let phase = Phase::Out {
            notice,
            error: None,
        };
        self.set_phase(phase, changes);
        self.set_servers(Servers::None, changes);
    }
}

/// What a session check found.
enum Checked {
    /// Signed in online: list the servers.
    In,
    /// Anything else: nothing more to do.
    Done,
}

/// How many times a change of the page parsers is made again on newer ones.
const PARSERS_TRIES: usize = 5;

fn parsers_of(stored: Vec<serde_json::Value>) -> Result<PageParsers> {
    let parsers = serde_json::from_value(serde_json::Value::Array(stored));
    (parsers.map(PageParsers::new))
        .map_err(|e| Error::malformed(format!("page parsers: {e}"), None))
}

impl Account {
    /// The account of the user on `cloud`, the token kept in `store`. `remembered` is
    /// what the app kept from the last run ([`Remembered`]). Nothing is read until
    /// [`Self::restore`]: the phase is [`Phase::Restoring`].
    pub fn new(
        cloud: CloudClient,
        store: Arc<dyn TokenStore>,
        remembered: Remembered,
        listener: impl OnAccountChange,
    ) -> Account {
        let tokens = Arc::new(CloudTokenSource::new(cloud.clone(), String::new()));
        Account {
            inner: Arc::new(Inner {
                cloud,
                store,
                tokens,
                state: Mutex::new(State {
                    phase: Phase::Restoring,
                    servers: Servers::None,
                    remembered,
                    token: None,
                    epoch: 0,
                    listing: 0,
                    warning: None,
                    device: None,
                    #[cfg(all(feature = "desktop-auth", not(target_arch = "wasm32")))]
                    google: Err(text::GOOGLE_NOT_CONFIGURED.to_owned()),
                    #[cfg(all(feature = "desktop-auth", not(target_arch = "wasm32")))]
                    canceller: None,
                }),
                persist: Mutex::new(()),
                listener: Arc::new(listener),
            }),
        }
    }

    /// The Google client of [`Self::sign_in_google`], or why there is none
    /// ([`google_config`]). Without it, sign-in in the browser is unavailable.
    #[cfg(all(feature = "desktop-auth", not(target_arch = "wasm32")))]
    pub fn with_google(self, config: std::result::Result<GoogleDesktopConfig, String>) -> Self {
        self.lock().google = config;
        self
    }

    /// What this device is: told to the cloud at each start and sign-in, so the user finds
    /// it among their devices ([`Self::devices`]). Without it, the session has no name.
    pub fn with_device(self, device: ThisDevice) -> Self {
        self.lock().device = Some(device);
        self
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn persist(&self) -> MutexGuard<'_, ()> {
        self.inner
            .persist
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Changes the state with `change`, then tells the listener, the lock released.
    fn update<R>(&self, change: impl FnOnce(&mut State, &mut Vec<AccountChange>) -> R) -> R {
        let mut changes = Vec::new();
        let result = change(&mut self.lock(), &mut changes);
        self.tell(changes);
        result
    }

    /// Tells the listener of `changes`, each once, no lock held.
    fn tell(&self, changes: Vec<AccountChange>) {
        let mut told = Vec::with_capacity(changes.len());
        for change in changes {
            if !told.contains(&change) {
                told.push(change);
                (self.inner.listener)(change);
            }
        }
    }

    /// The cloud client.
    pub fn cloud(&self) -> &CloudClient {
        &self.inner.cloud
    }

    /// Server tokens for the user's session, for the app's server connections
    /// (`RedseatClient::connect_http_with`, `ClientOptions::with_token_source`). It
    /// follows the session: a new sign-in reaches the connections already open.
    pub fn token_source(&self) -> Arc<CloudTokenSource> {
        Arc::clone(&self.inner.tokens)
    }

    pub fn phase(&self) -> Phase {
        self.lock().phase.clone()
    }

    pub fn servers(&self) -> Servers {
        self.lock().servers.clone()
    }

    /// What the app keeps for the next run.
    pub fn remembered(&self) -> Remembered {
        self.lock().remembered.clone()
    }

    /// The session, when signed in (offline too).
    pub fn session(&self) -> Option<CloudSession> {
        match &self.lock().phase {
            Phase::In { session, .. } => Some(session.clone()),
            _ => None,
        }
    }

    /// The signed-in user's name, as [`display_name`] gives it.
    pub fn display_name(&self) -> Option<String> {
        match &self.lock().phase {
            Phase::In { session, .. } => Some(display_name(&session.user)),
            _ => None,
        }
    }

    /// Signed in offline: [`Self::reconnect`] tries the cloud again.
    pub fn is_offline(&self) -> bool {
        matches!(self.lock().phase, Phase::In { offline: true, .. })
    }

    /// A problem that does not stop anything, worded: the credential store did not
    /// keep or forget the token. Cleared by the next action.
    pub fn warning(&self) -> Option<String> {
        self.lock().warning.clone()
    }

    /// Why the sign-in in the browser cannot start in this build, if it cannot: no
    /// Google client ([`Self::with_google`]). `None` without feature `desktop-auth`
    /// (on the web, the host signs in to Google).
    pub fn sign_in_unavailable(&self) -> Option<String> {
        #[cfg(all(feature = "desktop-auth", not(target_arch = "wasm32")))]
        {
            self.lock().google.as_ref().err().cloned()
        }
        #[cfg(not(all(feature = "desktop-auth", not(target_arch = "wasm32"))))]
        {
            None
        }
    }

    /// Reads the saved token and checks it with the cloud, then lists the servers.
    /// Also the Retry of [`Phase::Failed`].
    pub async fn restore(&self) {
        let epoch = self.update(|state, changes| {
            let epoch = state.begin();
            state.warning = None;
            state.set_phase(Phase::Restoring, changes);
            state.set_servers(Servers::None, changes);
            epoch
        });
        let unfinished = Unfinished::new(self, epoch);
        let token = match self.inner.store.load() {
            Ok(Some(token)) => token,
            Ok(None) => {
                self.settle(epoch, |state, changes| state.sign_out(None, changes));
                return unfinished.done();
            }
            Err(error) => {
                let notice = text::session_unreadable(&error);
                self.settle(epoch, |state, changes| {
                    state.sign_out(Some(notice), changes)
                });
                return unfinished.done();
            }
        };
        let checked = self.inner.cloud.get_session(&token).await;
        let checked = self.checked(epoch, token, checked, false);
        unfinished.done();
        if let Some(Checked::In) = checked {
            self.enter(epoch).await;
        }
    }

    /// Signed in offline: checks the session with the cloud again. Reached: online,
    /// the servers listed again; still unreachable: offline still; ended: signed out.
    pub async fn reconnect(&self) {
        let (epoch, token) = {
            let state = self.lock();
            match (&state.phase, &state.token) {
                (Phase::In { offline: true, .. }, Some(token)) => (state.epoch, token.clone()),
                _ => return,
            }
        };
        let checked = self.inner.cloud.get_session(&token).await;
        if let Some(Checked::In) = self.checked(epoch, token, checked, true) {
            self.enter(epoch).await;
        }
    }

    /// Applies the cloud's answer about `token`, unless a newer action replaced this
    /// one. `reconnecting`: the user is signed in offline already.
    fn checked(
        &self,
        epoch: u64,
        token: String,
        checked: Result<Option<CloudSession>>,
        reconnecting: bool,
    ) -> Option<Checked> {
        let expired = matches!(checked, Ok(None));
        let outcome = self.update(|state, changes| {
            if state.epoch != epoch {
                return None;
            }
            Some(match checked {
                Ok(Some(session)) => {
                    self.inner.tokens.set_session_token(session.token.clone());
                    state.token = Some(session.token.clone());
                    state.remember_user(&session.user, changes);
                    let phase = Phase::In {
                        session,
                        offline: false,
                    };
                    state.set_phase(phase, changes);
                    if !matches!(state.servers, Servers::Listed { .. }) {
                        state.set_servers(Servers::Loading, changes);
                    }
                    Checked::In
                }
                Ok(None) => {
                    state.epoch += 1;
                    self.inner.tokens.set_session_token(String::new());
                    state.sign_out(Some(text::SESSION_EXPIRED.to_owned()), changes);
                    Checked::Done
                }
                Err(error) if reconnecting => {
                    if let Servers::Listed {
                        stale: Some(stale), ..
                    } = &mut state.servers
                    {
                        let now = text::servers_failed(&error);
                        if *stale != now {
                            *stale = now;
                            changes.push(AccountChange::Servers);
                        }
                    }
                    Checked::Done
                }
                Err(error) => match state.remembered.user.clone() {
                    Some(user) if is_offline(&error) => {
                        self.inner.tokens.set_session_token(token.clone());
                        state.token = Some(token.clone());
                        let session = CloudSession {
                            token,
                            expires_at: 0,
                            user,
                        };
                        let phase = Phase::In {
                            session,
                            offline: true,
                        };
                        state.set_phase(phase, changes);
                        let stale = text::servers_failed(&error);
                        let servers = match state.remembered.servers.is_empty() {
                            true => Servers::Failed(stale),
                            false => Servers::Listed {
                                servers: state.remembered.servers.clone(),
                                stale: Some(stale),
                            },
                        };
                        state.set_servers(servers, changes);
                        Checked::Done
                    }
                    _ => {
                        state.token = Some(token);
                        state.set_phase(Phase::Failed(text::restore_failed(&error)), changes);
                        Checked::Done
                    }
                },
            })
        });
        if expired && outcome.is_some() {
            // The expiry raised the epoch by one, under the check that it was `epoch`.
            self.forget_saved_token(epoch + 1);
        }
        outcome
    }

    /// Forgets the saved token of an expired session, a failure kept as the warning.
    /// Only while `epoch` is current, under the persist lock: a newer sign-in that
    /// saved its token keeps it.
    fn forget_saved_token(&self, epoch: u64) {
        let cleared = {
            let _persist = self.persist();
            if self.lock().epoch != epoch {
                return;
            }
            self.inner.store.clear()
        };
        if let Err(error) = cleared {
            let warning = text::session_not_forgotten(&error);
            self.update(|state, changes| {
                state.warning = Some(warning);
                changes.push(AccountChange::Phase);
            });
        }
    }

    /// Applies `change` unless a newer action replaced this one.
    fn settle(&self, epoch: u64, change: impl FnOnce(&mut State, &mut Vec<AccountChange>)) {
        self.update(|state, changes| {
            if state.epoch == epoch {
                change(state, changes);
            }
        });
    }

    /// Lists the servers again, when signed in.
    pub async fn reload_servers(&self) {
        let epoch = {
            let state = self.lock();
            match state.phase {
                Phase::In { .. } => state.epoch,
                _ => return,
            }
        };
        self.list_servers(epoch).await;
    }

    /// The user's page parsers, kept in their account. The app keeps the last ones read,
    /// for when the cloud isn't reachable.
    pub async fn page_parsers(&self) -> Result<PageParsers> {
        let stored = self.inner.cloud.page_parsers(&self.token()?).await?;
        parsers_of(stored.parsers)
    }

    /// Changes the user's page parsers as they are now in their account, not as the app
    /// last read them: another device may have changed them. `change` runs again when one
    /// does meanwhile. What they are then.
    pub async fn change_page_parsers(
        &self,
        change: impl Fn(&mut PageParsers) + Send + Sync,
    ) -> Result<PageParsers> {
        let token = self.token()?;
        for _ in 0..PARSERS_TRIES {
            let stored = self.inner.cloud.page_parsers(&token).await?;
            let before = parsers_of(stored.parsers)?;
            let mut parsers = before.clone();
            change(&mut parsers);
            if parsers == before {
                return Ok(parsers);
            }
            let changed = StoredPageParsers {
                version: stored.version,
                parsers: (parsers.own().iter())
                    .map(|parser| serde_json::json!(parser))
                    .collect(),
            };
            let saved = (self.inner.cloud)
                .save_page_parsers(&changed, &token)
                .await?;
            if saved.is_some() {
                return Ok(parsers);
            }
        }
        Err(Error::malformed(
            "the page parsers keep changing on another device",
            None,
        ))
    }

    /// The browser tabs the user pinned, in all their libraries, the first pinned first:
    /// kept in their account, so they are on all their devices.
    pub async fn pinned_tabs(&self) -> Result<Vec<PinnedTab>> {
        self.inner.cloud.pinned_tabs(&self.token()?).await
    }

    /// Pins `tab` on all the user's devices, and gives it as it is pinned.
    pub async fn pin_tab(&self, tab: TabToPin) -> Result<PinnedTab> {
        let id = self.inner.cloud.pin_tab(&tab, &self.token()?).await?;
        Ok(PinnedTab { id, tab })
    }

    /// Unpins the tab `id` on all the user's devices.
    pub async fn unpin_tab(&self, id: &str) -> Result<()> {
        self.inner.cloud.unpin_tab(id, &self.token()?).await
    }

    /// Where the user is signed in, the last used first. `NotFound` from a cloud that
    /// doesn't tell.
    pub async fn devices(&self) -> Result<Vec<Device>> {
        self.inner.cloud.devices(&self.token()?).await
    }

    /// Renames the user's device `id`, for all their devices.
    pub async fn rename_device(&self, id: &str, name: &str) -> Result<()> {
        (self.inner.cloud)
            .rename_device(id, name.trim(), &self.token()?)
            .await
    }

    /// Signs another device of the user out. This one signs out with [`Self::sign_out`],
    /// which forgets its token too.
    pub async fn sign_out_device(&self, id: &str) -> Result<()> {
        self.inner.cloud.sign_out_device(id, &self.token()?).await
    }

    /// Signed in online: the servers are listed, then the cloud is told what this device
    /// is ([`Self::with_device`]).
    async fn enter(&self, epoch: u64) {
        self.list_servers(epoch).await;
        let (device, token) = {
            let state = self.lock();
            match (&state.device, &state.token) {
                (Some(device), Some(token)) if state.epoch == epoch => {
                    (device.info(), token.clone())
                }
                _ => return,
            }
        };
        // Told again at the next start: nothing of the app waits on it, and an older cloud
        // doesn't know it.
        let _ = self.inner.cloud.register_device(&device, &token).await;
    }

    fn token(&self) -> Result<String> {
        let session = self.session();
        (session.map(|session| session.token)).ok_or_else(|| Error::Unauthorized {
            status: None,
            message: text::SESSION_EXPIRED.to_owned(),
            path: None,
        })
    }

    async fn list_servers(&self, epoch: u64) {
        let started = self.update(|state, changes| {
            let token = state.token.clone()?;
            if state.epoch != epoch || !matches!(state.phase, Phase::In { .. }) {
                return None;
            }
            state.listing += 1;
            if !matches!(state.servers, Servers::Listed { .. }) {
                state.set_servers(Servers::Loading, changes);
            }
            Some((token, state.listing))
        });
        let Some((token, listing)) = started else {
            return;
        };
        let listed = self.inner.cloud.list_servers(&token).await;
        let ended = matches!(&listed, Err(error) if error.kind() == ErrorKind::Unauthorized);
        // The epoch the session ended at, to forget its saved token.
        let mut expired = None;
        let applied = self.update(|state, changes| {
            if state.epoch != epoch || state.listing != listing {
                return None;
            }
            match listed {
                Ok(servers) => {
                    if state.remembered.servers != servers {
                        state.remembered.servers = servers.clone();
                        changes.push(AccountChange::Remembered);
                    }
                    let servers = Servers::Listed {
                        servers,
                        stale: None,
                    };
                    state.set_servers(servers, changes);
                }
                Err(_) if ended => {
                    state.epoch += 1;
                    expired = Some(state.epoch);
                    self.inner.tokens.set_session_token(String::new());
                    state.sign_out(Some(text::SESSION_EXPIRED.to_owned()), changes);
                }
                Err(error) => {
                    let stale = text::servers_failed(&error);
                    let servers = match state.remembered.servers.is_empty() {
                        true => Servers::Failed(stale),
                        false => Servers::Listed {
                            servers: state.remembered.servers.clone(),
                            stale: Some(stale),
                        },
                    };
                    state.set_servers(servers, changes);
                }
            }
            Some(expired)
        });
        if let Some(Some(epoch)) = applied {
            self.forget_saved_token(epoch);
        }
    }

    /// Signs in with a Google ID token the host got itself (the web's Google step, a
    /// mobile SDK's), then saves the session and lists the servers. A refusal is
    /// [`Phase::Out`] with its `error`.
    pub async fn sign_in_with_id_token(&self, id_token: &str) {
        let epoch = self.begin_sign_in(Phase::Exchanging);
        let unfinished = Unfinished::new(self, epoch);
        let session = self
            .inner
            .cloud
            .sign_in_with_google_id_token(id_token)
            .await;
        let signed_in = self.signed_in(epoch, session.map_err(|e| text::cloud_error(&e)));
        unfinished.done();
        if signed_in {
            self.enter(epoch).await;
        }
    }

    /// Signs in with Google in the browser (feature `desktop-auth`, native; run on
    /// tokio: it listens on the loopback), then saves the session and lists the
    /// servers. `open_browser` opens the URL and says whether it did
    /// (`|url| google::open_browser(url).is_ok()` with feature `open-browser`); it may
    /// block a moment. While the user is in the browser the phase is [`Phase::Google`],
    /// whose `url` a "Reopen the browser" button opens again. [`Self::cancel`] stops it.
    #[cfg(all(feature = "desktop-auth", not(target_arch = "wasm32")))]
    pub async fn sign_in_google(&self, open_browser: impl FnOnce(&str) -> bool) {
        let config = self.lock().google.clone();
        let config = match config {
            Ok(config) => config,
            Err(message) => {
                self.update(|state, changes| {
                    state.begin();
                    let phase = Phase::Out {
                        notice: None,
                        error: Some(message),
                    };
                    state.set_phase(phase, changes);
                });
                return;
            }
        };
        let epoch = self.begin_sign_in(Phase::Starting);
        let unfinished = Unfinished::new(self, epoch);
        let sign_in = match GoogleSignIn::start(config).await {
            Ok(sign_in) => sign_in,
            Err(error) => {
                self.failed_sign_in(epoch, text::google_error(&error));
                return unfinished.done();
            }
        };
        let url = sign_in.authorization_url().to_owned();
        let current = self.update(|state, _| {
            let current = state.epoch == epoch;
            if current {
                state.canceller = Some(sign_in.canceller());
            }
            current
        });
        if !current {
            return unfinished.done();
        }
        let opened = open_browser(&url);
        self.settle(epoch, |state, changes| {
            let phase = Phase::Google {
                url,
                browser_failed: !opened,
            };
            state.set_phase(phase, changes);
        });
        let tokens = sign_in.finish().await;
        let id_token = match tokens {
            Ok(tokens) => tokens.id_token,
            Err(error) if error.kind() == ErrorKind::Cancelled => {
                self.settle(epoch, |state, changes| {
                    state.canceller = None;
                    state.set_phase(Phase::out(), changes);
                });
                return unfinished.done();
            }
            Err(error) => {
                self.failed_sign_in(epoch, text::google_error(&error));
                return unfinished.done();
            }
        };
        let current = self.update(|state, changes| {
            let current = state.epoch == epoch;
            if current {
                state.canceller = None;
                state.set_phase(Phase::Exchanging, changes);
            }
            current
        });
        if !current {
            return unfinished.done();
        }
        let session = (self.inner.cloud)
            .sign_in_with_google_id_token(&id_token)
            .await;
        let signed_in = self.signed_in(epoch, session.map_err(|e| text::cloud_error(&e)));
        unfinished.done();
        if signed_in {
            self.enter(epoch).await;
        }
    }

    /// Starts a sign-in at `phase`: it replaces any other action.
    fn begin_sign_in(&self, phase: Phase) -> u64 {
        self.update(|state, changes| {
            let epoch = state.begin();
            state.warning = None;
            state.set_phase(phase, changes);
            state.set_servers(Servers::None, changes);
            epoch
        })
    }

    #[cfg(all(feature = "desktop-auth", not(target_arch = "wasm32")))]
    fn failed_sign_in(&self, epoch: u64, message: String) {
        self.settle(epoch, |state, changes| {
            state.canceller = None;
            let phase = Phase::Out {
                notice: None,
                error: Some(message),
            };
            state.set_phase(phase, changes);
        });
    }

    /// Ends a sign-in with the cloud's answer: saved and signed in (true: list the
    /// servers), or signed out with why.
    fn signed_in(&self, epoch: u64, session: std::result::Result<CloudSession, String>) -> bool {
        let session = match session {
            Ok(session) => session,
            Err(message) => {
                self.settle(epoch, |state, changes| {
                    let phase = Phase::Out {
                        notice: None,
                        error: Some(message),
                    };
                    state.set_phase(phase, changes);
                });
                return false;
            }
        };
        // Checked, saved and signed in holding the state lock throughout, which every
        // action replacing this one takes to raise the epoch (restore, another sign-in,
        // cancel, sign-out): it either came first and this saves nothing, or comes
        // after and finds the user signed in. The persist lock orders the save with a
        // sign-out's clear. The token store call is short; the listener is told once
        // both locks are released.
        let mut changes = Vec::new();
        {
            let _persist = self.persist();
            let mut state = self.lock();
            if state.epoch != epoch {
                return false;
            }
            // Signed in for this run even if the store does not keep the token.
            let warning = (self.inner.store.save(&session.token))
                .err()
                .map(|error| text::session_not_kept(&error));
            self.inner.tokens.set_session_token(session.token.clone());
            state.token = Some(session.token.clone());
            state.warning = warning;
            state.remember_user(&session.user, &mut changes);
            let phase = Phase::In {
                session,
                offline: false,
            };
            state.set_phase(phase, &mut changes);
            state.set_servers(Servers::Loading, &mut changes);
        }
        self.tell(changes);
        true
    }

    /// Stops a sign-in under way ([`Phase::signing_in`]): signed out, without a message.
    /// Its future ends without changing anything more.
    pub fn cancel(&self) {
        // Under the persist lock: a sign-in saving its token meanwhile finishes first
        // (then there is nothing to cancel) or sees it was cancelled and saves nothing.
        // The listener is told once the lock is released.
        let mut changes = Vec::new();
        {
            let _persist = self.persist();
            let mut state = self.lock();
            if state.phase.signing_in() {
                state.begin();
                state.set_phase(Phase::out(), &mut changes);
            }
        }
        self.tell(changes);
    }

    /// Signs out at once, from any phase (also Sign in again from
    /// [`Phase::Failed`]): the token forgotten here and in the store, the servers
    /// dropped; the remembered user and servers stay. Gives the revocation of the
    /// session on the cloud, best effort, for the app to run or drop (offline, the
    /// session expires on its own); it needs nothing of the account. The app clears its
    /// own caches (local copies, thumbnails, full-size photos) then.
    #[must_use = "the session is revoked on the cloud only when the future runs"]
    pub fn sign_out(&self) -> impl std::future::Future<Output = ()> + use<> {
        // The store cleared and the epoch raised under the persist lock: a sign-in
        // still under way then sees it was replaced before it saves its token.
        let mut changes = Vec::new();
        let token = {
            let _persist = self.persist();
            let warning = (self.inner.store.clear())
                .err()
                .map(|error| text::session_not_forgotten(&error));
            let mut state = self.lock();
            state.begin();
            let token = state.token.take();
            if state.warning != warning {
                state.warning = warning;
                changes.push(AccountChange::Phase);
            }
            state.sign_out(None, &mut changes);
            // Under the state lock, as a sign-in sets it: one finishing next keeps its own.
            self.inner.tokens.set_session_token(String::new());
            token
        };
        self.tell(changes);
        let cloud = self.inner.cloud.clone();
        async move {
            if let Some(token) = token {
                // Offline: the token is forgotten anyway, and expires on its own.
                let _ = cloud.sign_out(&token).await;
            }
        }
    }
}

/// The cloud could not be reached: an offline start may go on with the user known.
fn is_offline(error: &Error) -> bool {
    matches!(error.kind(), ErrorKind::Network | ErrorKind::Timeout)
}

/// An action under way: dropped before [`Unfinished::done`] (its future dropped), it
/// leaves the user signed out when it was the last action and had not ended.
struct Unfinished {
    account: Option<Account>,
    epoch: u64,
}

impl Unfinished {
    fn new(account: &Account, epoch: u64) -> Self {
        Unfinished {
            account: Some(account.clone()),
            epoch,
        }
    }

    fn done(mut self) {
        self.account = None;
    }
}

impl Drop for Unfinished {
    fn drop(&mut self) {
        let Some(account) = self.account.take() else {
            return;
        };
        let epoch = self.epoch;
        account.update(|state, changes| {
            let busy = state.phase.signing_in() || state.phase == Phase::Restoring;
            if state.epoch == epoch && busy {
                state.begin();
                state.set_phase(Phase::out(), changes);
            }
        });
    }
}

#[cfg(test)]
mod tests;
