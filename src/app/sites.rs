//! The Sites page of a server's settings: the social sites the server reads with
//! gallery-dl (the server's `docs/GALLERY_DL.md`). Each site an admin adds becomes a
//! plugin (path `gallery-dl:<category>`), enabled per library and given a credential
//! like any other ([`plugins`](crate::app::plugins)); the Plugins page leaves them out
//! ([`plugins::sorted`](crate::app::plugins::sorted)).
//!
//! [`Sites`] is the list as read (the sites, the plugins and the credentials), what
//! each row shows ([`SiteRow`]) and the search over it. Signing in to a site is done in
//! a browser the app opens on [`SignIn::url`]: once the user is signed in there, the
//! app hands over the browser's cookies ([`BrowserCookie`]) and its user agent, and
//! [`SignIn::save`] makes the credential (cookies.txt text, [`cookies_txt`]), created
//! and given to the site's plugin, or updated, which is signing in again on the server
//! (a refused credential is used again).
//!
//! Only the server's admins see the sites: the server refuses the others
//! ([`hidden`]).

use std::collections::HashSet;

use rs_plugin_common_interfaces::CredentialType;
use serde_json::{Value, json};

use crate::app::filter::fold;
use crate::app::library_settings::Tone;
use crate::app::plugins;
use crate::server::ServerApi;
use crate::types::credential::Credential;
use crate::types::gallery_dl::{GalleryDlLogin, GalleryDlSite};
use crate::types::plugin::Plugin;
use crate::{Error, ErrorKind, Result};

#[cfg(test)]
mod tests;

/// The start of a site's plugin path: `gallery-dl:<category>`.
pub const PLUGIN_PREFIX: &str = "gallery-dl:";

/// What the page says under its title.
pub const DESCRIPTION: &str = "Social sites the server reads with gallery-dl. Add a site to follow people there and add their posts.";

/// What the page says while the server downloads the list of sites.
pub const NOT_READY: &str =
    "The server is still downloading gallery-dl's list of sites. Try again in a minute.";

/// What the sign-in says when the browser has no cookie of the site.
pub const NO_COOKIES: &str =
    "Sign in on the page first: the browser has no cookie of the site yet.";

/// Whether `plugin` is a gallery-dl site's.
pub fn is_site(plugin: &Plugin) -> bool {
    plugin.path.starts_with(PLUGIN_PREFIX)
}

/// Whether the server keeps the page from the user: refused (not an admin), or a
/// server without gallery-dl sites (404).
pub fn hidden(error: &Error) -> bool {
    matches!(
        error.kind(),
        ErrorKind::Forbidden | ErrorKind::Unauthorized | ErrorKind::NotFound
    )
}

/// Why an action on the sites failed: "Couldn’t add the site: the server can’t be
/// reached."
pub fn failure(action: &str, error: &Error) -> String {
    if let Error::Server { status: 503, .. } = error {
        return NOT_READY.to_owned();
    }
    let reason = match error.kind() {
        ErrorKind::Network | ErrorKind::Timeout => "the server can’t be reached.".to_owned(),
        ErrorKind::Forbidden | ErrorKind::Unauthorized => {
            "only the server's admins manage sites.".to_owned()
        }
        ErrorKind::NotFound => "the server doesn’t know this site.".to_owned(),
        _ => error.to_string(),
    };
    format!("Couldn’t {action}: {reason}")
}

/// What the site asks to sign in: "Sign-in required".
pub fn login_label(login: GalleryDlLogin) -> &'static str {
    match login {
        GalleryDlLogin::None => "No sign-in",
        GalleryDlLogin::Cookies => "Sign-in",
        GalleryDlLogin::Login => "Sign-in optional",
        GalleryDlLogin::LoginRequired => "Sign-in required",
        GalleryDlLogin::ApiKey => "API key",
        GalleryDlLogin::OAuth => "OAuth",
    }
}

/// Whether the user signs in to the site in a browser (its cookies). A site with a
/// login and password takes cookies too.
pub fn signs_in_in_browser(login: GalleryDlLogin) -> bool {
    matches!(
        login,
        GalleryDlLogin::Cookies | GalleryDlLogin::Login | GalleryDlLogin::LoginRequired
    )
}

/// Where an added site's account stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignInStatus {
    /// The site takes no credential.
    None,
    /// It takes one, and has none.
    SignedOut,
    SignedIn,
    /// The site refused its credential (it answered 401): not used until someone
    /// signs in again. The plugin's message.
    Refused(Option<String>),
}

impl SignInStatus {
    /// Its badge: "Signed in", "Sign in again"; none for a site without sign-in.
    pub fn label(&self) -> Option<(&'static str, Tone)> {
        match self {
            SignInStatus::None => None,
            SignInStatus::SignedOut => Some(("Not signed in", Tone::Muted)),
            SignInStatus::SignedIn => Some(("Signed in", Tone::Success)),
            SignInStatus::Refused(_) => Some(("Sign in again", Tone::Danger)),
        }
    }
}

/// A site as its row on the page shows it.
#[derive(Debug, Clone, PartialEq)]
pub struct SiteRow {
    /// gallery-dl's name of the site, its key.
    pub category: String,
    pub name: String,
    /// Its hosts: `x.com`, `twitter.com`.
    pub hosts: Vec<String>,
    pub login: GalleryDlLogin,
    /// The kinds of pages it reads: "User Profiles", "Posts".
    pub capabilities: Vec<String>,
    /// Its plugin's id once added.
    pub plugin: Option<String>,
    /// The libraries its plugin works in (none: all of them).
    pub libraries: Vec<String>,
    /// Its account, once added.
    pub status: SignInStatus,
    /// What to do to sign in, or where to learn how.
    pub help: Option<String>,
}

impl SiteRow {
    pub fn added(&self) -> bool {
        self.plugin.is_some()
    }

    /// Whether Sign in shows: added, and signed in to in a browser.
    pub fn signs_in(&self) -> bool {
        self.added() && signs_in_in_browser(self.login)
    }

    /// Under its name: "Sign-in required · User Profiles, Posts".
    pub fn summary(&self) -> String {
        let mut parts = vec![login_label(self.login).to_owned()];
        if !self.capabilities.is_empty() {
            parts.push(self.capabilities.join(", "));
        }
        parts.join(" · ")
    }

    /// What a search finds it by: its name, its category and its hosts.
    pub fn words(&self) -> Vec<String> {
        let mut words = vec![self.name.clone(), self.category.clone()];
        words.extend(self.hosts.iter().cloned());
        words
    }

    /// Whether a search for `query` finds it, case and accents aside.
    pub fn matches(&self, query: &str) -> bool {
        let query = fold(query.trim());
        query.is_empty() || self.words().iter().any(|word| fold(word).contains(&query))
    }
}

/// The page's list: the sites, with the plugins and credentials of those added.
#[derive(Debug, Clone, Default)]
pub struct Sites {
    sites: Vec<GalleryDlSite>,
    plugins: Vec<Plugin>,
    credentials: Vec<Credential>,
}

impl Sites {
    pub fn new(
        sites: Vec<GalleryDlSite>,
        plugins: Vec<Plugin>,
        credentials: Vec<Credential>,
    ) -> Self {
        Sites {
            sites,
            plugins,
            credentials,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.sites.is_empty()
    }

    /// The rows a search for `query` finds (all of them when empty): the sites added
    /// first, each by name.
    pub fn rows(&self, query: &str) -> Vec<SiteRow> {
        let mut rows: Vec<SiteRow> = (self.sites.iter())
            .map(|site| self.row(site))
            .filter(|row| row.matches(query))
            .collect();
        rows.sort_by_key(|row| (!row.added(), row.name.to_lowercase()));
        rows
    }

    pub fn site(&self, category: &str) -> Option<&GalleryDlSite> {
        self.sites.iter().find(|site| site.category == category)
    }

    /// The plugin of a site added.
    pub fn plugin(&self, category: &str) -> Option<&Plugin> {
        let id = self.site(category)?.plugin.as_ref()?;
        self.plugins.iter().find(|plugin| &plugin.id == id)
    }

    /// The site of a plugin: a library's plugin to sign in again may be one.
    pub fn site_of_plugin(&self, plugin: &str) -> Option<&GalleryDlSite> {
        (self.sites.iter()).find(|site| site.plugin.as_deref() == Some(plugin))
    }

    fn credential(&self, plugin: &Plugin) -> Option<&Credential> {
        let id = plugin.credential.as_ref()?;
        self.credentials
            .iter()
            .find(|credential| &credential.id == id)
    }

    fn row(&self, site: &GalleryDlSite) -> SiteRow {
        let plugin = self.plugin(&site.category);
        let status = match plugin {
            _ if site.login == GalleryDlLogin::None => SignInStatus::None,
            Some(plugin) if plugin.credential.is_some() => match self.credential(plugin) {
                Some(credential) if credential.refused.is_some() => {
                    SignInStatus::Refused(credential.refused_reason.clone())
                }
                _ => SignInStatus::SignedIn,
            },
            _ => SignInStatus::SignedOut,
        };
        let mut seen = HashSet::new();
        let capabilities = (site.capabilities.iter())
            .filter(|capability| seen.insert(capability.label.as_str()))
            .map(|capability| capability.label.clone())
            .collect();
        SiteRow {
            category: site.category.clone(),
            name: site.name.clone(),
            hosts: hosts(site),
            login: site.login,
            capabilities,
            plugin: site.plugin.clone(),
            libraries: plugin
                .map(|plugin| plugin.libraries.clone())
                .unwrap_or_default(),
            status,
            help: site.credential_help.clone(),
        }
    }

    /// The site added (the server answered its plugin).
    pub fn added(&mut self, plugin: Plugin) {
        let category = plugin.path.strip_prefix(PLUGIN_PREFIX).map(str::to_owned);
        if let Some(site) =
            (self.sites.iter_mut()).find(|site| Some(&site.category) == category.as_ref())
        {
            site.plugin = Some(plugin.id.clone());
        }
        self.plugin_changed(plugin);
    }

    /// A site's plugin as the server answered.
    pub fn plugin_changed(&mut self, plugin: Plugin) {
        match self.plugins.iter_mut().find(|p| p.id == plugin.id) {
            Some(p) => *p = plugin,
            None => self.plugins.push(plugin),
        }
    }

    /// A credential as the server answered.
    pub fn credential_changed(&mut self, credential: Credential) {
        match (self.credentials.iter_mut()).find(|c| c.id == credential.id) {
            Some(c) => *c = credential,
            None => self.credentials.push(credential),
        }
    }

    /// The site removed (its plugin uninstalled).
    pub fn removed(&mut self, category: &str) {
        if let Some(site) = self.sites.iter_mut().find(|site| site.category == category)
            && let Some(id) = site.plugin.take()
        {
            self.plugins.retain(|plugin| plugin.id != id);
        }
    }

    /// What signing in to a site added takes, `None` when it isn't added or isn't
    /// signed in to in a browser.
    pub fn sign_in(&self, category: &str) -> Option<SignIn> {
        let site = self.site(category)?;
        let plugin = self.plugin(category)?;
        if !signs_in_in_browser(site.login) {
            return None;
        }
        let url = match &plugin.credential_type {
            Some(CredentialType::Cookies { url }) if !url.is_empty() => url.clone(),
            _ => site.domains.first()?.clone(),
        };
        // Only a cookies credential is changed: its kind can't be.
        let existing = (self.credential(plugin))
            .filter(|credential| matches!(credential.kind, CredentialType::Cookies { .. }))
            .cloned();
        Some(SignIn {
            category: site.category.clone(),
            name: site.name.clone(),
            plugin: plugin.id.clone(),
            url,
            help: site.credential_help.clone(),
            hosts: hosts(site),
            existing,
        })
    }
}

/// A site's hosts, without `www.`, each once.
fn hosts(site: &GalleryDlSite) -> Vec<String> {
    let mut hosts: Vec<String> = Vec::new();
    for host in site.domains.iter().filter_map(|domain| host_of(domain)) {
        if !hosts.contains(&host) {
            hosts.push(host);
        }
    }
    hosts
}

/// The host of a URL, lower case, without `www.` nor a port.
fn host_of(url: &str) -> Option<String> {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#']).next()?;
    let host = authority.rsplit('@').next()?.split(':').next()?;
    let host = host.trim().trim_end_matches('.').to_lowercase();
    let host = host.strip_prefix("www.").map(str::to_owned).unwrap_or(host);
    (!host.is_empty()).then_some(host)
}

// --- Signing in

/// A cookie of the browser the user signed in with, as the app reads it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct BrowserCookie {
    pub name: String,
    pub value: String,
    /// Its domain, with or without its leading dot.
    pub domain: String,
    pub path: String,
    pub secure: bool,
    /// When it expires (Unix seconds); `None` for a session cookie.
    pub expires: Option<i64>,
}

/// Whether a cookie of `domain` goes to one of `hosts`: the same, a subdomain of
/// one, or a parent domain of one.
fn cookie_for(domain: &str, hosts: &[String]) -> bool {
    let domain = domain.trim().trim_start_matches('.').to_lowercase();
    !domain.is_empty()
        && hosts.iter().any(|host| {
            *host == domain
                || domain.ends_with(&format!(".{host}"))
                || host.ends_with(&format!(".{domain}"))
        })
}

/// The cookies of the site's `hosts` as Netscape cookies.txt text, the text gallery-dl
/// reads; `None` without any. Each cookie applies to its domain's subdomains too (the
/// rule of the server's own cookie lines); a session cookie expires at 0. A cookie
/// with a tab or a line break in it, which the format can't hold, is left out.
pub fn cookies_txt(cookies: &[BrowserCookie], hosts: &[String]) -> Option<String> {
    let mut text = String::from("# Netscape HTTP Cookie File\n");
    let mut any = false;
    for cookie in cookies {
        let fields = [&cookie.name, &cookie.value, &cookie.domain, &cookie.path];
        let unwritable = fields
            .iter()
            .any(|field| field.contains(['\t', '\n', '\r']));
        if cookie.name.is_empty() || unwritable || !cookie_for(&cookie.domain, hosts) {
            continue;
        }
        let domain = cookie.domain.trim().trim_start_matches('.').to_lowercase();
        let path = if cookie.path.is_empty() {
            "/"
        } else {
            &cookie.path
        };
        let secure = if cookie.secure { "TRUE" } else { "FALSE" };
        let expires = cookie.expires.unwrap_or(0).max(0);
        text.push_str(&format!(
            ".{domain}\tTRUE\t{path}\t{secure}\t{expires}\t{}\t{}\n",
            cookie.name, cookie.value
        ));
        any = true;
    }
    any.then_some(text)
}

/// The browser's user agent as the site saw it, to send with its cookies (a site may
/// end a session used with another one). Takes `navigator.userAgent` as read, or the
/// JSON a web view's script answers; an Android web view's `; wv` is left out (some
/// sites refuse web views).
pub fn user_agent(read: &str) -> String {
    let read = read.trim();
    let agent = serde_json::from_str::<String>(read).unwrap_or_else(|_| read.to_owned());
    agent
        .replace("; wv)", ")")
        .replace("; wv;", ";")
        .trim()
        .to_owned()
}

/// What signing in to a site takes: where the browser opens, what to tell the user,
/// and the credential it makes.
#[derive(Debug, Clone)]
pub struct SignIn {
    pub category: String,
    pub name: String,
    /// The site's plugin.
    pub plugin: String,
    /// Where the browser opens: the site's sign-in page, else its first domain.
    pub url: String,
    /// What to do, or where to learn how (the site's `credential_help`).
    pub help: Option<String>,
    /// The hosts whose cookies are kept.
    pub hosts: Vec<String>,
    /// The plugin's cookies credential, changed rather than made again.
    existing: Option<Credential>,
}

impl SignIn {
    /// The window's title: "Sign in to Bluesky".
    pub fn title(&self) -> String {
        format!("Sign in to {}", self.name)
    }

    /// What the window says above the page.
    pub fn instructions(&self) -> String {
        format!(
            "Sign in to {} on this page, then choose Done. The server gets the site's cookies and this browser's user agent.",
            self.name
        )
    }

    /// The credential made from the browser's cookies and its user agent
    /// ([`user_agent`]), or why not ([`NO_COOKIES`]).
    pub fn save(
        &self,
        cookies: &[BrowserCookie],
        user_agent: &str,
    ) -> std::result::Result<SignInSave, &'static str> {
        let text = cookies_txt(cookies, &self.hosts).ok_or(NO_COOKIES)?;
        let agent = Value::String(user_agent.to_owned());
        let credential = match &self.existing {
            Some(existing) => {
                let mut credential = existing.clone();
                credential.password = Some(text);
                match &mut credential.settings {
                    Value::Object(settings) => {
                        settings.insert("userAgent".to_owned(), agent);
                    }
                    settings => *settings = json!({ "userAgent": agent }),
                }
                credential
            }
            None => Credential {
                id: String::new(),
                name: self.name.clone(),
                source: format!("plugin:{PLUGIN_PREFIX}{}", self.category),
                kind: CredentialType::Cookies {
                    url: self.url.clone(),
                },
                login: None,
                password: Some(text),
                settings: json!({ "userAgent": agent }),
                user_ref: None,
                refresh_token: None,
                expires: None,
                refused: None,
                refused_reason: None,
            },
        };
        Ok(SignInSave {
            plugin: self.plugin.clone(),
            create: self.existing.is_none(),
            credential,
        })
    }
}

/// The credential a sign-in saves.
#[derive(Debug, Clone)]
pub struct SignInSave {
    /// The site's plugin, given the credential when made.
    pub plugin: String,
    pub credential: Credential,
    /// Made, then given to the plugin; else changed (the plugin's own).
    pub create: bool,
}

/// What a sign-in saved: the credential, and the plugin when it was given it.
#[derive(Debug, Clone)]
pub struct SignedIn {
    pub credential: Credential,
    pub plugin: Option<Plugin>,
}

impl SignInSave {
    /// Sends it: the credential changed (which signs in again: the server clears its
    /// refusal), or made, then given to the plugin.
    pub async fn send(self, api: &ServerApi) -> Result<SignedIn> {
        if !self.create {
            let credential = api.update_credential(&self.credential).await?;
            return Ok(SignedIn {
                credential,
                plugin: None,
            });
        }
        let credential = api.add_credential(&self.credential).await?;
        let plugin = api
            .update_plugin(&self.plugin, &plugins::set_credential(&credential.id))
            .await?;
        Ok(SignedIn {
            credential,
            plugin: Some(plugin),
        })
    }
}

/// What the page says once a sign-in is saved.
pub fn signed_in(name: &str) -> String {
    format!("Signed in to {name}.")
}

/// What the page says once a site is added.
pub fn added(name: &str) -> String {
    format!("{name} was added. Choose its libraries, and sign in if it needs it.")
}

/// The question before removing a site.
pub fn remove_title(name: &str) -> String {
    format!("Remove “{name}”?")
}

/// What removing a site does.
pub const REMOVE_DESCRIPTION: &str =
    "Its plugin is uninstalled: its libraries and credential are forgotten. It can be added again.";
