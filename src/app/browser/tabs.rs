//! The tabs of a library's browser ([`BrowserTabs`]): which ones there are, which one shows,
//! how long each stays ([`TabKind`]) and what is kept of them. The app has the pages: it
//! draws the [`TabRow`]s, has a page for each one that is `open`, and tells what the pages
//! say.
//!
//! - A tab the user opened, or kept, is there until they close it. The app keeps its
//!   address and title between sessions, on this device ([`BrowserTabs::kept`]).
//! - A link of the app (a person's, a follow's post) opens in a temporary tab: the next link
//!   takes its place, and it closes when the browser is left, unless the user keeps it.
//! - A tab the user pins is on all their devices, first in the list: their Redseat account
//!   keeps the address and title it had then ([`Account::pinned_tabs`]), each for a library.
//!   The user may give it another name, kept in the title's place. It opens there again each
//!   session, wherever its page went.

use std::sync::{Mutex, MutexGuard, PoisonError};

use serde::{Deserialize, Serialize};

use super::{START_PAGE, TabLink};
use crate::app::account::Account;
use crate::app::text;
use crate::cloud::{PinnedTab, TabToPin};
use crate::error::Result;

/// How long a tab stays.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum TabKind {
    /// Until the browser is left, or another link of the app takes its place.
    Temporary,
    /// Until it is closed.
    Kept,
    /// Until it is unpinned, on all the user's devices.
    Pinned,
}

/// A tab, as an app lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct TabRow {
    pub id: u32,
    /// Its page's title, or its site. A pinned one's stays the same, wherever its page went.
    pub label: String,
    /// Where its page is, or opens.
    pub url: String,
    pub kind: TabKind,
    /// The one the browser shows, or shows again.
    pub current: bool,
    /// It has its page: the others load theirs when they are shown.
    pub open: bool,
    /// It had its page since the app started, `open` still or not. Closing a pinned one
    /// changes nothing otherwise: an app offers it for these.
    pub used: bool,
}

/// The tabs, in the order they are listed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct TabsView {
    pub rows: Vec<TabRow>,
    /// The tab on screen; `None` when the browser isn't, or once it is left: the tab shown
    /// was closed and no other takes its place.
    pub shown: Option<u32>,
}

/// The tabs as they are kept on the device.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct SavedTabs {
    tabs: Vec<SavedTab>,
    /// Which one shows.
    current: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SavedTab {
    url: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    title: String,
    /// Its id in the account, when it is pinned: `url` and `title` are as pinned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pin: Option<String>,
}

/// What the account keeps of a pinned tab.
#[derive(Debug, Clone)]
struct Pin {
    id: String,
    url: String,
    title: String,
}

impl From<PinnedTab> for Pin {
    fn from(PinnedTab { id, tab }: PinnedTab) -> Self {
        let TabToPin { url, title, .. } = tab;
        Pin { id, url, title }
    }
}

#[derive(Debug)]
struct Tab {
    id: u32,
    temporary: bool,
    pin: Option<Pin>,
    /// As its page last said them.
    url: String,
    title: String,
    open: bool,
    /// It had its page since the app started, and wasn't closed: `open` or not, a page being
    /// closed when it is out of sight for long.
    used: bool,
}

impl Tab {
    fn unopened(id: u32, url: String, title: String, pin: Option<Pin>) -> Self {
        Tab {
            id,
            temporary: false,
            pin,
            url,
            title,
            open: false,
            used: false,
        }
    }

    fn pinned(id: u32, pin: Pin) -> Self {
        Self::unopened(id, pin.url.clone(), pin.title.clone(), Some(pin))
    }

    fn kind(&self) -> TabKind {
        match (&self.pin, self.temporary) {
            (Some(_), _) => TabKind::Pinned,
            (None, true) => TabKind::Temporary,
            (None, false) => TabKind::Kept,
        }
    }

    /// Pins it as `pin`, or unpins it; a temporary tab stays then.
    fn set_pin(&mut self, pin: Option<Pin>) {
        self.pin = pin;
        self.temporary = false;
    }
}

/// The tabs of the browser of a library: see the [module](self).
#[derive(Debug)]
pub struct BrowserTabs {
    /// The ids of the server and of its library, whose pinned tabs are here.
    server: String,
    library: String,
    state: Mutex<State>,
}

#[derive(Debug, Default)]
struct State {
    tabs: Vec<Tab>,
    /// The tab shown, or shown again when the browser is: always one of them, but when
    /// there are none.
    current: Option<u32>,
    next_id: u32,
    /// The browser is on screen.
    visible: bool,
    /// The temporary tab opened over something else of the library, and shown since:
    /// closed, that shows again.
    visiting: bool,
    /// The tab shown before the temporary one, shown again once that one is gone.
    before: Option<u32>,
    /// The account is being told of a change of a pinned tab: one at a time.
    pinning: bool,
    /// How many changes it was told, and lists it was asked: the pinned tabs read before
    /// the last of them may be older.
    asked: u64,
}

/// A change the account is told of, over once dropped: its answer came, or nobody waits for
/// it any more.
struct Pinning<'a>(&'a BrowserTabs);

impl Drop for Pinning<'_> {
    fn drop(&mut self) {
        self.0.state().pinning = false;
    }
}

impl BrowserTabs {
    /// The tabs of the browser of `library`, on `server` (their ids), as they were `kept`:
    /// none when that can't be read. Only the pages of the web come back.
    pub fn new(server: &str, library: &str, kept: Option<&str>) -> Self {
        let mut saved = (kept.and_then(|kept| serde_json::from_str::<SavedTabs>(kept).ok()))
            .unwrap_or_default();
        let before = saved.tabs.iter().take(saved.current);
        saved.current = before.filter(|tab| is_web(&tab.url)).count();
        saved.tabs.retain(|tab| is_web(&tab.url));
        let mut state = State::default();
        for SavedTab { url, title, pin } in saved.tabs {
            let id = state.new_id();
            let pin = pin.map(|id| Pin {
                id,
                url: url.clone(),
                title: title.clone(),
            });
            state.tabs.push(Tab::unopened(id, url, title, pin));
        }
        state.current = state.at_or_last(saved.current);
        BrowserTabs {
            server: server.to_owned(),
            library: library.to_owned(),
            state: Mutex::new(state),
        }
    }

    /// What is to be kept on the device, for [`BrowserTabs::new`]: all but the temporary tab.
    pub fn kept(&self) -> String {
        let state = self.state();
        let kept = || state.tabs.iter().filter(|tab| !tab.temporary);
        let current = match state.current_tab() {
            Some(tab) if tab.temporary => state.before,
            tab => tab.map(|tab| tab.id),
        };
        let tabs = SavedTabs {
            tabs: kept()
                .map(|tab| match tab.pin.clone() {
                    Some(Pin { id, url, title }) => SavedTab {
                        url,
                        title,
                        pin: Some(id),
                    },
                    None => SavedTab {
                        url: tab.url.clone(),
                        title: tab.title.clone(),
                        pin: None,
                    },
                })
                .collect(),
            current: kept()
                .position(|tab| Some(tab.id) == current)
                .unwrap_or_default(),
        };
        // Texts and numbers: always written.
        serde_json::to_string(&tabs).unwrap_or_default()
    }

    pub fn view(&self) -> TabsView {
        let state = self.state();
        let row = |tab: &Tab| TabRow {
            id: tab.id,
            label: match &tab.pin {
                Some(pin) => label(&pin.url, &pin.title),
                None => label(&tab.url, &tab.title),
            },
            url: tab.url.clone(),
            kind: tab.kind(),
            current: state.current == Some(tab.id),
            open: tab.open,
            used: tab.used,
        };
        TabsView {
            rows: state.tabs.iter().map(row).collect(),
            shown: state.current.filter(|_| state.visible),
        }
    }

    /// The browser shows, on the last tab it showed: a new one on `home` when there is none
    /// (the start page without one).
    pub fn enter(&self, home: Option<&str>) {
        let mut state = self.state();
        match state.current {
            Some(id) => state.show(id),
            None => state.open(home, false),
        }
    }

    pub fn show(&self, id: u32) {
        self.state().show(id);
    }

    /// Opens `url` in a new tab and shows it; the start page when `None`.
    pub fn open(&self, url: Option<&str>) {
        self.state().open(url, false);
    }

    /// Opens a link of the app in a temporary tab, in place of the last one, over what
    /// shows of the library: the browser is left if the tab is closed before another one is
    /// shown.
    pub fn visit(&self, url: &str) {
        let mut state = self.state();
        state.close_temporary();
        state.open(Some(url), true);
        state.visiting = true;
    }

    /// Opens a link of the page of the tab `from`: it shows only if that tab still does,
    /// and loads behind it otherwise.
    pub fn open_link(&self, from: u32, link: &TabLink) {
        let mut state = self.state();
        let shown = state.visible && state.current == Some(from);
        if link.front && shown {
            state.open(Some(&link.url), false);
        } else {
            state.add(Some(&link.url), false);
        }
    }

    /// Keeps the temporary tab `id`: a tab as those the user opens.
    pub fn keep(&self, id: u32) {
        let mut state = self.state();
        if let Some(tab) = state.tab_mut(id).filter(|tab| tab.temporary) {
            tab.temporary = false;
            state.visiting = false;
        }
    }

    /// The page of the tab `id` is at `url`, titled `title`. Nothing changes for one that
    /// isn't of the web (none loaded yet, or an error's, is no place to come back to), nor
    /// once it is closed: a pinned tab is back where it was pinned.
    pub fn told(&self, id: u32, url: &str, title: &str) {
        let mut state = self.state();
        let Some(tab) = state.tab_mut(id).filter(|tab| tab.open && is_web(url)) else {
            return;
        };
        // Until its page has one, the title it had when it was kept.
        if !title.is_empty() || tab.url != url {
            title.clone_into(&mut tab.title);
        }
        url.clone_into(&mut tab.url);
    }

    /// Closes the tab `id`; another one shows in its place. Of a pinned one, only the page
    /// closes: it opens again where it was pinned.
    pub fn close(&self, id: u32) {
        self.state().close(id);
    }

    /// Closes all the tabs but the pinned ones, whose pages go on. When the one shown closes,
    /// a pinned one in use shows in its place.
    pub fn close_unpinned(&self) {
        let mut state = self.state();
        let unpinned = |tab: &Tab| tab.pin.is_none();
        let shown = state.visible && state.current_tab().is_some_and(unpinned);
        while let Some(ix) = state.tabs.iter().rposition(unpinned) {
            state.remove(ix);
        }
        state.closed(shown);
    }

    /// The browser leaves the screen: its pages go on, hidden, but the temporary one, which
    /// closes.
    pub fn hide(&self) {
        self.state().hide();
    }

    /// The page of the tab `id` is closed, being out of sight; the tab stays where it was.
    pub fn unload(&self, id: u32) {
        let mut state = self.state();
        let shown = state.current.filter(|_| state.visible);
        if let Some(tab) = state.tab_mut(id).filter(|tab| Some(tab.id) != shown) {
            tab.open = false;
        }
    }

    /// All the pages are closed, for an app whose pages go with its browser: it
    /// [hides](Self::hide) too. The tabs stay where they were.
    pub fn close_pages(&self) {
        let mut state = self.state();
        state.hide();
        for tab in &mut state.tabs {
            tab.open = false;
        }
    }

    /// Reads the library's pinned tabs of the user's account: those of other devices come,
    /// and those unpinned there go, but the ones in use here, which stay as the others.
    /// Those last read stay when it fails.
    pub async fn read_pins(&self, account: &Account) -> Result<()> {
        let asked = {
            let mut state = self.state();
            if state.pinning {
                return Ok(());
            }
            state.asked += 1;
            state.asked
        };
        let pins = account.pinned_tabs().await?;
        let here = |PinnedTab { tab, .. }: &PinnedTab| {
            tab.server == self.server && tab.library == self.library && is_web(&tab.url)
        };
        let pins = pins.into_iter().filter(here).map(Pin::from).collect();
        let mut state = self.state();
        if state.asked == asked {
            state.set_pins(pins);
        }
        Ok(())
    }

    /// Pins the tab `id` where its page is now, or unpins it: on all the user's devices, so
    /// once their account has it. The error is worded for the screen.
    ///
    /// Nothing changes while the account is told of another one.
    pub async fn toggle_pin(&self, account: &Account, id: u32) -> Result<(), String> {
        let (pin, to_pin) = {
            let mut state = self.state();
            let Some(tab) = state.tab(id).filter(|_| !state.pinning) else {
                return Ok(());
            };
            let (pin, to_pin) = (tab.pin.clone(), self.to_pin(&tab.url, &tab.title));
            // Pinned here already, by another tab: that one takes the place of this one.
            let same = |tab: &&Tab| (tab.pin.as_ref()).is_some_and(|pin| pin.url == to_pin.url);
            let other = state.tabs.iter().find(same).map(|tab| tab.id);
            if let Some(other) = other.filter(|_| pin.is_none()) {
                if state.current == Some(id) {
                    match state.visible {
                        true => state.show(other),
                        false => state.current = Some(other),
                    }
                }
                state.close(id);
                return Ok(());
            }
            state.start_pinning();
            (pin, to_pin)
        };
        let _pinning = Pinning(self);
        let pin = match pin {
            None => Some(told("Couldn’t pin the tab", account.pin_tab(to_pin).await)?),
            Some(pin) => {
                told("Couldn’t unpin the tab", account.unpin_tab(&pin.id).await)?;
                None
            }
        };
        self.state().pinned(id, pin.map(Pin::from));
        Ok(())
    }

    /// Names the pinned tab `id`, on all the user's devices, so once their account has it.
    /// Nothing changes without a name, or while the account is told of another change. The
    /// error is worded for the screen.
    pub async fn rename(&self, account: &Account, id: u32, name: &str) -> Result<(), String> {
        let name = name.trim();
        let to_pin = {
            let mut state = self.state();
            let pin = state.tab(id).and_then(|tab| tab.pin.as_ref());
            let Some(pin) = pin.filter(|pin| !name.is_empty() && pin.title != name) else {
                return Ok(());
            };
            if state.pinning {
                return Ok(());
            }
            // An address pinned again takes its new title.
            let to_pin = self.to_pin(&pin.url, name);
            state.start_pinning();
            to_pin
        };
        let _pinning = Pinning(self);
        let pin = told("Couldn’t rename the tab", account.pin_tab(to_pin).await)?;
        // It keeps its place.
        if let Some(tab) = self.state().tab_mut(id) {
            tab.set_pin(Some(pin.into()));
        }
        Ok(())
    }

    fn to_pin(&self, url: &str, title: &str) -> TabToPin {
        TabToPin {
            server: self.server.clone(),
            library: self.library.clone(),
            url: url.to_owned(),
            title: title.to_owned(),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl State {
    fn new_id(&mut self) -> u32 {
        self.next_id += 1;
        self.next_id
    }

    fn position(&self, id: u32) -> Option<usize> {
        self.tabs.iter().position(|tab| tab.id == id)
    }

    fn tab(&self, id: u32) -> Option<&Tab> {
        self.tabs.iter().find(|tab| tab.id == id)
    }

    fn tab_mut(&mut self, id: u32) -> Option<&mut Tab> {
        self.tabs.iter_mut().find(|tab| tab.id == id)
    }

    fn current_tab(&self) -> Option<&Tab> {
        self.tab(self.current?)
    }

    /// The id of the tab at `ix`, else of the last one.
    fn at_or_last(&self, ix: usize) -> Option<u32> {
        let tab = self.tabs.get(ix).or_else(|| self.tabs.last());
        tab.map(|tab| tab.id)
    }

    /// Adds a tab after the others, its page loading.
    fn add(&mut self, url: Option<&str>, temporary: bool) -> u32 {
        let id = self.new_id();
        let url = url.unwrap_or(START_PAGE).to_owned();
        self.tabs.push(Tab {
            temporary,
            open: true,
            used: true,
            ..Tab::unopened(id, url, String::new(), None)
        });
        self.current.get_or_insert(id);
        id
    }

    fn open(&mut self, url: Option<&str>, temporary: bool) {
        let id = self.add(url, temporary);
        self.show(id);
    }

    fn show(&mut self, id: u32) {
        let Some(tab) = self.tab_mut(id) else {
            return;
        };
        // Kept from another session, or closed being out of sight: its page loads now.
        tab.open = true;
        tab.used = true;
        if self.current != Some(id) {
            if self.tab(id).is_some_and(|tab| tab.temporary) {
                self.before = self.current;
            }
            self.current = Some(id);
            self.visiting = false;
        }
        self.visible = true;
    }

    fn hide(&mut self) {
        self.visible = false;
        self.visiting = false;
        self.close_temporary();
    }

    fn close_temporary(&mut self) {
        if let Some(ix) = self.tabs.iter().position(|tab| tab.temporary) {
            self.remove(ix);
        }
    }

    /// Takes the tab at `ix` out. When it was the current one, the next is, else the one
    /// before; the one shown before a temporary tab.
    fn remove(&mut self, ix: usize) {
        let removed = self.tabs.remove(ix);
        if self.current == Some(removed.id) {
            let before = (removed.temporary).then(|| self.before.take()).flatten();
            let before = before.filter(|id| self.tab(*id).is_some());
            self.current = before.or(self.at_or_last(ix));
        }
    }

    fn close(&mut self, id: u32) {
        let Some(ix) = self.position(id) else {
            return;
        };
        let shown = self.visible && self.current == Some(id);
        match self.tabs[ix].pin.clone() {
            Some(pin) => self.tabs[ix] = Tab::pinned(id, pin),
            None => self.remove(ix),
        }
        self.closed(shown);
    }

    /// Tabs closed, the one shown among them when `shown`: another one shows, or the browser
    /// is left.
    fn closed(&mut self, shown: bool) {
        if shown {
            match self.next().filter(|_| !self.visiting) {
                Some(id) => self.show(id),
                None => self.hide(),
            }
        }
    }

    /// The tab to show once the current one closed: the next, else the one before. Not a
    /// pinned one not in use: nobody asked for it.
    fn next(&self) -> Option<u32> {
        let (before, after) = self.tabs.split_at(self.position(self.current?)?);
        let shows = |tab: &&Tab| tab.pin.is_none() || tab.used;
        let next = after.iter().find(shows);
        (next.or_else(|| before.iter().rev().find(shows))).map(|tab| tab.id)
    }

    /// Runs `change`, which moves the tabs: the current one stays, else the one at its place.
    fn moving(&mut self, change: impl FnOnce(&mut Self)) {
        let ix = self.current.and_then(|id| self.position(id));
        change(self);
        let gone = self.current_tab().is_none();
        if gone {
            self.current = self.at_or_last(ix.unwrap_or_default());
        }
    }

    fn set_pins(&mut self, pins: Vec<Pin>) {
        self.moving(|state| {
            let (mut pinned, others): (Vec<_>, Vec<_>) =
                state.tabs.drain(..).partition(|tab| tab.pin.is_some());
            for pin in pins {
                let is = |tab: &Tab| tab.pin.as_ref().is_some_and(|had| had.id == pin.id);
                let tab = match pinned.iter().position(is).map(|ix| pinned.remove(ix)) {
                    Some(tab) if tab.used => Tab {
                        pin: Some(pin),
                        ..tab
                    },
                    Some(tab) => Tab::pinned(tab.id, pin),
                    None => Tab::pinned(state.new_id(), pin),
                };
                state.tabs.push(tab);
            }
            for mut tab in pinned.into_iter().filter(|tab| tab.used) {
                tab.set_pin(None);
                state.tabs.push(tab);
            }
            state.tabs.extend(others);
        });
    }

    fn start_pinning(&mut self) {
        self.pinning = true;
        self.asked += 1;
    }

    /// The account pinned the tab `id` as `pin`, or unpinned it: it is the last of the pinned
    /// ones, or the first of the others.
    fn pinned(&mut self, id: u32, pin: Option<Pin>) {
        self.visiting &= self.current != Some(id);
        self.moving(|state| {
            let had = state.position(id).map(|ix| state.tabs.remove(ix));
            let tab = match (had, pin) {
                // Closed meanwhile: it only stayed as it was pinned.
                (Some(tab), None) if !tab.used => return,
                (Some(mut tab), pin) => {
                    tab.set_pin(pin);
                    tab
                }
                // Closed meanwhile, but pinned.
                (None, Some(pin)) => Tab::pinned(state.new_id(), pin),
                (None, None) => return,
            };
            let others = state.tabs.iter().position(|tab| tab.pin.is_none());
            state.tabs.insert(others.unwrap_or(state.tabs.len()), tab);
        });
    }
}

/// What the account answered, else that it `failed` and why.
fn told<T>(failed: &str, answer: Result<T>) -> Result<T, String> {
    answer.map_err(|error| text::pinned_tab_error(failed, &error))
}

/// What a tab is called: its page's title, else its site.
fn label(url: &str, title: &str) -> String {
    let title = title.trim();
    if !title.is_empty() {
        return title.to_owned();
    }
    let site = url.split_once("://").map_or(url, |(_, rest)| rest);
    let site = site.split(['/', '?', '#']).next().unwrap_or_default();
    match site.strip_prefix("www.").unwrap_or(site) {
        "" => text::NEW_TAB.to_owned(),
        site => site.to_owned(),
    }
}

fn is_web(url: &str) -> bool {
    let starts = |scheme: &str| {
        (url.get(..scheme.len())).is_some_and(|start| start.eq_ignore_ascii_case(scheme))
    };
    starts("https://") || starts("http://")
}

#[cfg(test)]
mod tests;
