//! What the server needs a person for before some of its work goes on (the server's
//! `docs/PLUGINS.md` "Blockers"): an anti-bot check on a site (`verify`) or a sign-in
//! for a plugin (`signIn`), each with the work waiting on it. Once a person has done
//! it, the server runs that work again by itself.
//!
//! - [`BlockerList`]: the open blockers, oldest first, as read ([`crate::ServerApi::get_blockers`])
//!   and kept current by the `blockers` events ([`BlockerList::apply`]).
//! - The wording: what to do ([`to_do`]: "Pass the check on a.example", "Sign in for
//!   Some plugin"), what waits ([`waiting_text`]: "3 downloads and 1 import wait"),
//!   the badge ([`badge`]), all in [`BlockerRow`].
//! - Solving ([`Solve`]): a check is passed in a browser the app opens on
//!   [`SiteCheck::url`]; [`SiteCheck::session`] makes the [`SiteSession`] from the
//!   browser's cookies and user agent, stored with
//!   [`crate::ServerApi::set_site_session`]: the server closes the blocker, and its
//!   `deleted` event follows. A sign-in is done on the plugin's site the same way when
//!   the plugin signs in there ([`PluginSite`], the plugin's `domains` and
//!   `sign_in`), else with the
//!   plugin's credential (the Plugins and Sites pages, `update_credential`).
//! - [`Blockers`] (with `mirror`): a server's list followed live through its copy,
//!   with its plugins for their names, dismissing one, storing a session.
//!
//! Only the server's admins see blockers and store sessions: the server refuses the
//! others ([`hidden`]).

use crate::app::sites::BrowserCookie;
use crate::types::ElementAction;
use crate::types::blocker::{
    BlockedWork, BlockedWorkKind, Blocker, BlockerNeed, BlockersMessage, SiteSession,
};
use crate::types::plugin::Plugin;
use crate::{Error, ErrorKind};
use rs_plugin_common_interfaces::PluginSignIn;
use rs_plugin_common_interfaces::request::RsCookie;

#[cfg(test)]
mod tests;

#[cfg(feature = "mirror")]
pub use live::Blockers;

/// The title of the list: "Needs you".
pub const TITLE: &str = "Needs you";

/// What the list says when nothing waits for a person.
pub const NOTHING: &str = "Nothing needs you.";

/// What saving a session says when the browser has no usable cookie of the site.
pub const NO_SESSION_COOKIES: &str =
    "The browser has no cookie of the site yet: pass the check or sign in on the page first.";

/// What saving a session says without the browser's user agent.
pub const NO_USER_AGENT: &str = "The browser's user agent couldn't be read.";

// --- Domains, as the server reads them

/// A session's domain as the server stores it (its `normalize_domain`): trimmed, lower
/// case, without its leading dot; `None` when it isn't a bare domain (a scheme, a path,
/// a port, a space), has an empty label, a single one, or ends in digits only (an IP
/// address, `localhost`, a top-level domain alone).
pub fn normalize_domain(domain: &str) -> Option<String> {
    let normalized = domain.trim().trim_start_matches('.').to_ascii_lowercase();
    let allowed = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
    if normalized.is_empty()
        || !normalized.chars().all(allowed)
        || normalized.split('.').any(str::is_empty)
    {
        return None;
    }
    let (_, last) = normalized.rsplit_once('.')?;
    if last.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    Some(normalized)
}

/// The domain of a check at `url`, the one the server opens its blocker on and solves
/// with a session stored under it (its `check_domain`): an http(s) URL without user
/// info, its host lower case without a trailing dot nor a leading `www.`, a domain a
/// session can be stored for ([`normalize_domain`]). `None` otherwise.
pub fn check_domain(url: &str) -> Option<String> {
    let parsed = url::Url::parse(url.trim()).ok()?;
    if !matches!(parsed.scheme(), "http" | "https")
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return None;
    }
    let host = parsed.host_str()?.to_ascii_lowercase();
    let host = host.strip_suffix('.').unwrap_or(&host);
    normalize_domain(host.strip_prefix("www.").unwrap_or(host))
}

/// Whether `host` is `domain` or one of its subdomains: a session of `domain` is used
/// for `host`, and solves its check.
pub fn covers(domain: &str, host: &str) -> bool {
    host == domain
        || host
            .strip_suffix(domain)
            .is_some_and(|rest| rest.ends_with('.'))
}

// --- The list

/// The open blockers of a server, oldest first (the server's order: when opened, then
/// by id). Made from [`crate::ServerApi::get_blockers`], kept current with the
/// `blockers` events.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct BlockerList {
    blockers: Vec<Blocker>,
}

impl BlockerList {
    pub fn new(mut blockers: Vec<Blocker>) -> Self {
        sort(&mut blockers);
        BlockerList { blockers }
    }

    /// Applies a `blockers` event: `added` and `updated` put the blocker in, in place
    /// of the one known; `deleted` (solved or dismissed) takes it out.
    pub fn apply(&mut self, message: BlockersMessage) {
        for change in message.blockers {
            match change.action {
                ElementAction::Deleted => self.remove(&change.blocker.id),
                ElementAction::Added | ElementAction::Updated => {
                    match (self.blockers.iter_mut()).find(|known| known.id == change.blocker.id) {
                        Some(known) => *known = change.blocker,
                        None => self.blockers.push(change.blocker),
                    }
                }
            }
        }
        sort(&mut self.blockers);
    }

    /// Takes a blocker out (dismissed by the user: its event follows).
    pub fn remove(&mut self, id: &str) {
        self.blockers.retain(|blocker| blocker.id != id);
    }

    pub fn blockers(&self) -> &[Blocker] {
        &self.blockers
    }

    pub fn get(&self, id: &str) -> Option<&Blocker> {
        self.blockers.iter().find(|blocker| blocker.id == id)
    }

    pub fn len(&self) -> usize {
        self.blockers.len()
    }

    pub fn is_empty(&self) -> bool {
        self.blockers.is_empty()
    }

    /// Each blocker as the list shows it ([`BlockerRow::new`]); `site` gives what a
    /// plugin's sign-in takes, by plugin id.
    pub fn rows(&self, plugins: &[Plugin], site: impl Fn(&str) -> PluginSite) -> Vec<BlockerRow> {
        (self.blockers.iter())
            .map(|blocker| {
                let site = match &blocker.need {
                    BlockerNeed::SignIn { plugin, .. } => site(plugin),
                    BlockerNeed::Verify { .. } => PluginSite::default(),
                };
                BlockerRow::new(blocker, plugins, &site)
            })
            .collect()
    }
}

fn sort(blockers: &mut [Blocker]) {
    blockers.sort_by(|a, b| a.opened.cmp(&b.opened).then_with(|| a.id.cmp(&b.id)));
}

// --- Wording

/// A plugin's name, from the server's plugins (`get_plugins`), else its id.
pub fn plugin_name(plugin: &str, plugins: &[Plugin]) -> String {
    (plugins.iter())
        .find(|known| known.id == plugin)
        .map(|known| known.name.trim())
        .filter(|name| !name.is_empty())
        .unwrap_or(plugin)
        .to_owned()
}

/// What to do: "Pass the check on a.example", "Sign in for Some plugin".
pub fn to_do(need: &BlockerNeed, plugins: &[Plugin]) -> String {
    match need {
        BlockerNeed::Verify { domain, .. } => format!("Pass the check on {domain}"),
        BlockerNeed::SignIn { plugin, .. } => {
            format!("Sign in for {}", plugin_name(plugin, plugins))
        }
    }
}

/// A kind of waiting work, counted: "1 download", "3 imports".
fn counted(kind: BlockedWorkKind, count: usize) -> String {
    let (one, many) = match kind {
        BlockedWorkKind::Download => ("download", "downloads"),
        BlockedWorkKind::QueueImport => ("import", "imports"),
        BlockedWorkKind::AutoImport => ("auto import", "auto imports"),
        BlockedWorkKind::FollowCheck => ("follow check", "follow checks"),
        BlockedWorkKind::PersonSearch => ("search", "searches"),
    };
    format!("{count} {}", if count == 1 { one } else { many })
}

/// What waits, by kind with its count: "1 download waits", "3 downloads and 1 import
/// wait", "2 downloads, 1 import and 1 search wait"; `None` when nothing waits (a
/// check met by playing a source: the player asks again).
pub fn waiting_text(waiting: &[BlockedWork]) -> Option<String> {
    const KINDS: [BlockedWorkKind; 5] = [
        BlockedWorkKind::Download,
        BlockedWorkKind::QueueImport,
        BlockedWorkKind::AutoImport,
        BlockedWorkKind::FollowCheck,
        BlockedWorkKind::PersonSearch,
    ];
    let parts: Vec<String> = KINDS
        .into_iter()
        .filter_map(|kind| {
            let count = waiting.iter().filter(|work| work.kind == kind).count();
            (count > 0).then(|| counted(kind, count))
        })
        .collect();
    let (last, rest) = parts.split_last()?;
    let list = if rest.is_empty() {
        last.clone()
    } else {
        format!("{} and {last}", rest.join(", "))
    };
    let verb = if waiting.len() == 1 { "waits" } else { "wait" };
    Some(format!("{list} {verb}"))
}

/// The badge of the list: the number of open blockers, "99+" past 99; `None` at 0.
pub fn badge(count: usize) -> Option<String> {
    match count {
        0 => None,
        1..=99 => Some(count.to_string()),
        _ => Some("99+".to_owned()),
    }
}

/// Whether the server keeps blockers and sessions from the user: refused (not an
/// admin), or a server without them (404).
pub fn hidden(error: &Error) -> bool {
    matches!(
        error.kind(),
        ErrorKind::Forbidden | ErrorKind::Unauthorized | ErrorKind::NotFound
    )
}

/// Why closing a blocker failed: "Couldn’t dismiss it: only the server's admins can
/// do this." A 404 is a blocker closed already.
pub fn failure(action: &str, error: &Error) -> String {
    match error.kind() {
        ErrorKind::NotFound => format!("Couldn’t {action}: it is done already."),
        _ => session_failure(action, error),
    }
}

/// Why storing a session failed: "Couldn’t save the check: only the server's admins
/// can do this." A 404 is a server that keeps no sessions ([`NO_SESSIONS`]).
pub fn session_failure(action: &str, error: &Error) -> String {
    let reason = match error.kind() {
        ErrorKind::Network | ErrorKind::Timeout => "the server can’t be reached.".to_owned(),
        ErrorKind::Forbidden | ErrorKind::Unauthorized => {
            "only the server's admins can do this.".to_owned()
        }
        ErrorKind::NotFound => NO_SESSIONS.to_owned(),
        _ => error.to_string(),
    };
    format!("Couldn’t {action}: {reason}")
}

/// A server without sessions (older): update it.
pub const NO_SESSIONS: &str = "the server can’t keep sessions; update it.";

// --- A plugin's sign-in on its site

/// How a plugin's page shows Sign in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignInButton {
    /// Not at all.
    Hidden,
    /// Offered, not put forward.
    Offered,
    /// Shown by default.
    Shown,
}

/// What a plugin's sign-in on its own site takes: the sites it reads
/// (`Plugin::domains`), where a session stored for one signs it in, and how much it
/// wants it (`Plugin::sign_in`, a [`PluginSignIn`]: `None` when its domains only take
/// the sessions of anti-bot checks). The default (no domains, `None`) signs in with a
/// credential only.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PluginSite {
    /// Each a domain covering its subdomains (`a.example`).
    pub domains: Vec<String>,
    pub sign_in: PluginSignIn,
}

impl PluginSite {
    /// The plugin's, as the server reports it (`get_plugins`): its `domains` and
    /// `sign_in`. A server older than them reports neither: the default.
    pub fn of(plugin: &Plugin) -> PluginSite {
        PluginSite {
            domains: plugin.domains.clone(),
            sign_in: plugin.sign_in,
        }
    }

    /// The domains a session can be stored for ([`normalize_domain`]), each once.
    pub fn session_domains(&self) -> Vec<String> {
        let mut domains: Vec<String> = Vec::new();
        for domain in self.domains.iter().filter_map(|d| normalize_domain(d)) {
            if !domains.contains(&domain) {
                domains.push(domain);
            }
        }
        domains
    }

    /// Whether it signs in on its site: domains to store a session for, and a site
    /// that takes a sign-in.
    pub fn signs_in_on_site(&self) -> bool {
        self.sign_in != PluginSignIn::None && !self.session_domains().is_empty()
    }

    /// How its page shows Sign in on its site: by default when required, as an option
    /// when optional, not at all otherwise.
    pub fn sign_in_button(&self) -> SignInButton {
        if !self.signs_in_on_site() {
            return SignInButton::Hidden;
        }
        match self.sign_in {
            PluginSignIn::Required => SignInButton::Shown,
            PluginSignIn::Optional => SignInButton::Offered,
            PluginSignIn::None => SignInButton::Hidden,
        }
    }

    /// The sign-in on its site of the plugin `plugin` (its id) named `name`; `None`
    /// when it doesn't sign in there ([`Self::signs_in_on_site`]).
    pub fn sign_in(&self, plugin: &str, name: &str) -> Option<SiteSignInFlow> {
        if !self.signs_in_on_site() {
            return None;
        }
        let domains = self.session_domains();
        Some(SiteSignInFlow {
            plugin: plugin.to_owned(),
            name: name.to_owned(),
            url: format!("https://{}/", domains.first()?),
            domains,
        })
    }
}

/// Signing in for a plugin on its own site: the browser opens [`Self::url`], the user
/// signs in, and the sessions of its domains are stored
/// ([`crate::ServerApi::set_site_session`], each of [`Self::sessions`]). The server
/// then signs the plugin in with them (its `signIn` blocker closes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SiteSignInFlow {
    /// The plugin's id.
    pub plugin: String,
    /// Its name, for the window.
    pub name: String,
    /// Where the browser opens: its first domain's home page.
    pub url: String,
    /// The domains whose sessions are stored, as the server stores them.
    pub domains: Vec<String>,
}

impl SiteSignInFlow {
    /// The window's title: "Sign in for Some plugin".
    pub fn title(&self) -> String {
        format!("Sign in for {}", self.name)
    }

    /// What the window says above the page.
    pub fn instructions(&self) -> String {
        format!(
            "Sign in on this page, then choose Done. The server keeps the site's cookies and this browser's user agent for {}.",
            self.name
        )
    }

    /// A session per domain the browser has cookies of ([`session`]), or why none
    /// ([`NO_SESSION_COOKIES`], [`NO_USER_AGENT`]).
    pub fn sessions(
        &self,
        cookies: &[BrowserCookie],
        user_agent: &str,
    ) -> std::result::Result<Vec<SiteSession>, &'static str> {
        let mut sessions = Vec::new();
        for domain in &self.domains {
            match session(domain, cookies, user_agent) {
                Ok(session) => sessions.push(session),
                Err(NO_USER_AGENT) => return Err(NO_USER_AGENT),
                Err(_) => {}
            }
        }
        if sessions.is_empty() {
            return Err(NO_SESSION_COOKIES);
        }
        Ok(sessions)
    }
}

// --- Solving

/// An anti-bot check to pass in a browser.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SiteCheck {
    /// Where the browser opens: the page that asked for the check.
    pub url: String,
    /// What the session is stored under, exactly as the server matches it.
    pub domain: String,
}

impl SiteCheck {
    /// The check of a `verify` blocker.
    pub fn new(domain: &str, url: &str) -> Self {
        SiteCheck {
            url: url.to_owned(),
            domain: normalize_domain(domain).unwrap_or_else(|| domain.to_owned()),
        }
    }

    /// The check of a source waiting for one at `url` (a request's `requireUser` +
    /// `verify`); `None` when the server can't store a session for its site
    /// ([`check_domain`]).
    pub fn of_url(url: &str) -> Option<Self> {
        Some(SiteCheck {
            domain: check_domain(url)?,
            url: url.to_owned(),
        })
    }

    /// The window's title: "Pass the check on a.example".
    pub fn title(&self) -> String {
        format!("Pass the check on {}", self.domain)
    }

    /// What the window says above the page.
    pub fn instructions(&self) -> String {
        format!(
            "Pass the check on this page, then choose Done. The server keeps the cookies of {} and this browser's user agent: it must reach the site from the same connection as this device.",
            self.domain
        )
    }

    /// The session to store from the browser's cookies and its user agent
    /// ([`session`]).
    pub fn session(
        &self,
        cookies: &[BrowserCookie],
        user_agent: &str,
    ) -> std::result::Result<SiteSession, &'static str> {
        session(&self.domain, cookies, user_agent)
    }
}

/// How to solve a blocker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Solve {
    /// Pass the check in a browser, then store the session ([`SiteCheck::session`]).
    Verify(SiteCheck),
    /// Sign in on the plugin's site in a browser, then store its sessions
    /// ([`SiteSignInFlow::sessions`]).
    SignInOnSite(SiteSignInFlow),
    /// Change or give the plugin's credential: the Plugins page, or the Sites page for
    /// a gallery-dl site (`site`, [`crate::app::sites::is_site`]; false when the plugin
    /// isn't in the list). `credential`, the refused one, when it has one.
    Credential {
        plugin: String,
        credential: Option<String>,
        site: bool,
    },
}

/// The button that closes a blocker without solving it.
pub const DISMISS: &str = "Dismiss";
/// What Dismiss does.
pub const DISMISS_HELP: &str = "Close it without doing it: the work waiting on it fails";

/// What the app says once a plugin is signed in on its site: "Signed in to Some
/// plugin. Its waiting work runs again."
pub fn signed_in_on_site(name: &str) -> String {
    format!("Signed in to {name}. Its waiting work runs again.")
}

impl Solve {
    /// Its button: "Verify…", "Sign in…" (both open a browser), "Open Sites" for a
    /// gallery-dl site's credential, else "Open Plugins".
    pub fn label(&self) -> &'static str {
        match self {
            Solve::Verify(_) => "Verify…",
            Solve::SignInOnSite(_) => "Sign in…",
            Solve::Credential { site: true, .. } => "Open Sites",
            Solve::Credential { site: false, .. } => "Open Plugins",
        }
    }

    /// How to solve `blocker`; `site` is what its plugin's sign-in takes (ignored for a
    /// check).
    pub fn of(blocker: &Blocker, plugins: &[Plugin], site: &PluginSite) -> Solve {
        match &blocker.need {
            BlockerNeed::Verify { domain, url } => Solve::Verify(SiteCheck::new(domain, url)),
            BlockerNeed::SignIn {
                plugin, credential, ..
            } => match site.sign_in(plugin, &plugin_name(plugin, plugins)) {
                Some(flow) => Solve::SignInOnSite(flow),
                None => Solve::Credential {
                    plugin: plugin.clone(),
                    credential: credential.clone(),
                    site: (plugins.iter())
                        .find(|known| &known.id == plugin)
                        .is_some_and(crate::app::sites::is_site),
                },
            },
        }
    }
}

/// A blocker as the list shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockerRow {
    pub id: String,
    /// What to do ([`to_do`]).
    pub title: String,
    /// What waits ([`waiting_text`]).
    pub waiting: Option<String>,
    /// What the site said, for a refused sign-in.
    pub reason: Option<String>,
    /// When it was met (Unix ms).
    pub opened: i64,
    pub solve: Solve,
}

impl BlockerRow {
    pub fn new(blocker: &Blocker, plugins: &[Plugin], site: &PluginSite) -> Self {
        let reason = match &blocker.need {
            BlockerNeed::SignIn { reason, .. } => reason.clone(),
            BlockerNeed::Verify { .. } => None,
        };
        BlockerRow {
            id: blocker.id.clone(),
            title: to_do(&blocker.need, plugins),
            waiting: waiting_text(&blocker.waiting),
            reason,
            opened: blocker.opened,
            solve: Solve::of(blocker, plugins, site),
        }
    }
}

/// The browser's user agent as the session keeps it: `navigator.userAgent` as read,
/// or the JSON a web view's script answers, trimmed. Kept exactly otherwise (unlike a
/// sign-in's credential, [`crate::app::sites::user_agent`]): a check's cookies work
/// only with that one.
pub fn session_user_agent(read: &str) -> String {
    let read = read.trim();
    (serde_json::from_str::<String>(read).unwrap_or_else(|_| read.to_owned()))
        .trim()
        .to_owned()
}

/// The session of `domain` ([`normalize_domain`]) from the browser's cookies and its
/// user agent ([`session_user_agent`]). Only cookies the server stores for it are kept
/// (any other makes it refuse the whole session): of the domain or a subdomain of it,
/// with a name and value a `Cookie` header can carry; a cookie without a path gets
/// `/`. Why not: [`NO_USER_AGENT`], [`NO_SESSION_COOKIES`].
pub fn session(
    domain: &str,
    cookies: &[BrowserCookie],
    user_agent: &str,
) -> std::result::Result<SiteSession, &'static str> {
    let user_agent = session_user_agent(user_agent);
    // A header value: visible ASCII and spaces only (the server refuses the session
    // otherwise).
    if user_agent.is_empty() || !user_agent.chars().all(|c| c == ' ' || c.is_ascii_graphic()) {
        return Err(NO_USER_AGENT);
    }
    let domain = normalize_domain(domain).ok_or(NO_SESSION_COOKIES)?;
    let cookies: Vec<RsCookie> = (cookies.iter())
        .filter_map(|cookie| session_cookie(cookie, &domain))
        .collect();
    if cookies.is_empty() {
        return Err(NO_SESSION_COOKIES);
    }
    Ok(SiteSession {
        domain,
        user_agent,
        cookies,
        stored: 0,
    })
}

/// A browser's cookie as the session of `domain` stores it, `None` when the server
/// would refuse it.
fn session_cookie(cookie: &BrowserCookie, domain: &str) -> Option<RsCookie> {
    let name = cookie.name.trim();
    // What a `Cookie` header carries: visible ASCII (and spaces in a value), no `;`.
    let bad_name = |c: char| !c.is_ascii_graphic() || matches!(c, '=' | ';');
    if name.is_empty() || name.chars().any(bad_name) {
        return None;
    }
    let bad_value = |c: char| !(c == ' ' || c.is_ascii_graphic()) || c == ';';
    if cookie.value.chars().any(bad_value) {
        return None;
    }
    let cookie_domain = cookie.domain.trim().to_ascii_lowercase();
    let cookie_domain = if cookie_domain.is_empty() {
        format!(".{domain}")
    } else {
        let (dot, bare) = match cookie_domain.strip_prefix('.') {
            Some(bare) => (".", bare),
            None => ("", cookie_domain.as_str()),
        };
        if normalize_domain(bare).as_deref() != Some(bare) || !covers(domain, bare) {
            return None;
        }
        format!("{dot}{bare}")
    };
    let path = if cookie.path.trim().is_empty() {
        "/".to_owned()
    } else {
        cookie.path.clone()
    };
    if !path.starts_with('/') || path.chars().any(char::is_control) {
        return None;
    }
    Some(RsCookie {
        domain: cookie_domain,
        http_only: false,
        path,
        secure: cookie.secure,
        expiration: cookie.expires.map(|seconds| seconds as f64),
        name: name.to_owned(),
        value: cookie.value.clone(),
    })
}

#[cfg(feature = "mirror")]
mod live {
    use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

    use tokio::sync::broadcast::error::RecvError;

    use super::{BlockerList, BlockerRow, BlockersMessage, PluginSite, badge, hidden};
    use crate::app::ServerCopy;
    use crate::error::{Error, ErrorKind, Result};
    use crate::mirror::runtime::{Task, spawn};
    use crate::mirror::{ConnectionState, MirrorEvent};
    use crate::server::ServerApi;
    use crate::types::blocker::{Blocker, BlockerNeed, SiteSession};
    use crate::types::plugin::Plugin;

    /// A server's open blockers, followed live: read once the copy is connected, read
    /// again each time it connects again (events missed meanwhile), kept current by
    /// the `blockers` events the copy hands over ([`MirrorEvent::Blockers`]). The
    /// server's plugins are read with them, for their names. Cheap to clone; clones
    /// share it. The listener is called on the copy's runtime each time it changes:
    /// read it again then.
    #[derive(Clone)]
    pub struct Blockers {
        shared: Arc<Shared>,
    }

    struct Shared {
        copy: ServerCopy,
        listener: Arc<dyn Fn() + Send + Sync>,
        state: Mutex<State>,
        follow: Mutex<Option<Task>>,
        /// One read at a time, so the events it replays are those met since it began.
        reading: tokio::sync::Mutex<()>,
    }

    #[derive(Default)]
    struct State {
        list: BlockerList,
        plugins: Vec<Plugin>,
        loaded: bool,
        /// The server refused the list: the user isn't an admin, or the server has
        /// no blockers. Not read again on reconnecting; a refresh that reads it shows
        /// it again.
        hidden: bool,
        error: Option<String>,
        /// The events applied while a read is under way, replayed on the list it
        /// reads: the server's list may predate them.
        during_read: Option<Vec<BlockersMessage>>,
    }

    impl Drop for Shared {
        fn drop(&mut self) {
            if let Some(task) = lock(&self.follow).take() {
                task.abort();
            }
        }
    }

    impl Blockers {
        /// Follows the blockers of `copy`'s server. `listener` is called on the copy's
        /// runtime.
        pub fn open(copy: ServerCopy, listener: impl Fn() + Send + Sync + 'static) -> Blockers {
            let blockers = Blockers {
                shared: Arc::new(Shared {
                    copy,
                    listener: Arc::new(listener),
                    state: Mutex::default(),
                    follow: Mutex::default(),
                    reading: tokio::sync::Mutex::default(),
                }),
            };
            blockers.follow();
            blockers
        }

        /// The open blockers, oldest first.
        pub fn blockers(&self) -> Vec<Blocker> {
            lock(&self.shared.state).list.blockers().to_vec()
        }

        /// How many are open.
        pub fn count(&self) -> usize {
            lock(&self.shared.state).list.len()
        }

        /// The badge ([`badge`]).
        pub fn badge(&self) -> Option<String> {
            badge(self.count())
        }

        /// The server's plugins, as last read (empty when they couldn't be).
        pub fn plugins(&self) -> Vec<Plugin> {
            lock(&self.shared.state).plugins.clone()
        }

        /// Each blocker as the list shows it, a plugin's sign-in on its site as
        /// [`PluginSite::of`] reads it from the plugins.
        pub fn rows(&self) -> Vec<BlockerRow> {
            let state = lock(&self.shared.state);
            let plugins = &state.plugins;
            state.list.rows(plugins, |id| {
                (plugins.iter())
                    .find(|plugin| plugin.id == id)
                    .map(PluginSite::of)
                    .unwrap_or_default()
            })
        }

        /// Each blocker as the list shows it, `site` giving what a plugin's sign-in
        /// takes, by plugin id.
        pub fn rows_with(&self, site: impl Fn(&str) -> PluginSite) -> Vec<BlockerRow> {
            let state = lock(&self.shared.state);
            state.list.rows(&state.plugins, site)
        }

        /// Read from the server at least once.
        pub fn loaded(&self) -> bool {
            lock(&self.shared.state).loaded
        }

        /// The server keeps them from the user ([`hidden`]): show nothing.
        pub fn hidden(&self) -> bool {
            lock(&self.shared.state).hidden
        }

        /// Why the last read failed.
        pub fn error(&self) -> Option<String> {
            lock(&self.shared.state).error.clone()
        }

        /// Closes a blocker without solving it: its waiting work fails. Out of the
        /// list at once (its event follows).
        pub async fn dismiss(&self, id: &str) -> Result<Blocker> {
            let closed = self.shared.api()?.dismiss_blocker(id).await;
            if matches!(&closed, Ok(_) | Err(Error::NotFound { .. })) {
                lock(&self.shared.state).list.remove(id);
                self.shared.tell();
            }
            closed
        }

        /// Stores a site's session: the server closes the blockers it solves and runs
        /// their work again; their events follow. The session stored.
        pub async fn store_session(&self, session: &SiteSession) -> Result<SiteSession> {
            self.shared.api()?.set_site_session(session).await
        }

        /// Reads the list again now.
        pub async fn refresh(&self) {
            self.shared.read().await;
        }

        fn follow(&self) {
            let mirror = self.shared.copy.mirror();
            // Subscribed first: no event is missed while the list is read.
            let mut events = mirror.subscribe();
            let connected = self.shared.copy.api().is_some();
            let weak: Weak<Shared> = Arc::downgrade(&self.shared);
            let future = async move {
                if connected && let Some(shared) = weak.upgrade() {
                    shared.read().await;
                }
                loop {
                    let event = events.recv().await;
                    let Some(shared) = weak.upgrade() else {
                        return;
                    };
                    match event {
                        Ok(MirrorEvent::Blockers(message)) => {
                            let unknown = {
                                let mut state = lock(&shared.state);
                                if let Some(during) = state.during_read.as_mut() {
                                    during.push(message.clone());
                                }
                                state.list.apply(message);
                                state.unknown_plugin()
                            };
                            shared.tell();
                            if unknown {
                                shared.read_plugins().await;
                            }
                        }
                        Ok(MirrorEvent::Connection(ConnectionState::Connected))
                        | Err(RecvError::Lagged(_)) => {
                            if !lock(&shared.state).hidden {
                                shared.read().await;
                            }
                        }
                        Ok(_) => {}
                        Err(RecvError::Closed) => return,
                    }
                }
            };
            let task = spawn(self.shared.copy.runtime().as_ref(), Box::pin(future));
            *lock(&self.shared.follow) = Some(task);
        }
    }

    impl Shared {
        fn api(&self) -> Result<ServerApi> {
            self.copy.api().ok_or_else(|| Error::Network {
                message: "Connect to the server first.".to_owned(),
                path: None,
            })
        }

        async fn read(&self) {
            let api = match self.api() {
                Ok(api) => api,
                Err(error) => {
                    lock(&self.state).error = Some(error.to_string());
                    self.tell();
                    return;
                }
            };
            let _reading = self.reading.lock().await;
            lock(&self.state).during_read = Some(Vec::new());
            let read = api.get_blockers().await;
            // Only for their names: a failure leaves the ids.
            let plugins = match &read {
                Ok(_) => api.get_plugins().await.ok(),
                Err(_) => None,
            };
            {
                let mut state = lock(&self.state);
                let during = state.during_read.take().unwrap_or_default();
                match read {
                    Ok(blockers) => {
                        let mut list = BlockerList::new(blockers);
                        // Each event says a blocker's state whole: replayed in order on
                        // a list read after some of them, the last one wins.
                        for message in during {
                            list.apply(message);
                        }
                        state.list = list;
                        if let Some(plugins) = plugins {
                            state.plugins = plugins;
                        }
                        state.loaded = true;
                        state.hidden = false;
                        state.error = None;
                    }
                    // Not signed in (401) is no refusal: read again on reconnecting.
                    Err(error) if hidden(&error) && error.kind() != ErrorKind::Unauthorized => {
                        state.list = BlockerList::default();
                        state.hidden = true;
                        state.loaded = true;
                        state.error = None;
                    }
                    Err(error) => state.error = Some(error.to_string()),
                }
            }
            self.tell();
        }

        /// Reads the plugins again: a blocker names one not known yet (installed
        /// since, or their read failed), whose name and sign-in they give.
        async fn read_plugins(&self) {
            let Ok(api) = self.api() else {
                return;
            };
            if let Ok(plugins) = api.get_plugins().await {
                lock(&self.state).plugins = plugins;
                self.tell();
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

    impl State {
        /// A sign-in blocker names a plugin the list doesn't know.
        fn unknown_plugin(&self) -> bool {
            (self.list.blockers().iter()).any(|blocker| match &blocker.need {
                BlockerNeed::SignIn { plugin, .. } => {
                    !self.plugins.iter().any(|known| &known.id == plugin)
                }
                _ => false,
            })
        }
    }

    fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
        mutex.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
