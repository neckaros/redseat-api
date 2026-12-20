//! A library's people import queue (on top of People, and the count on its badge):
//! what the server's follows in `Queue` mode found (a person's new posts, an author's
//! new books), waiting for the user to import or dismiss it
//! ([`crate::LibraryApi::get_person_queue`]). Read from the server when the copy is
//! connected, read again each time it connects again (events missed meanwhile), and
//! kept in line with the server's `person_queue` events, which the copy hands over
//! ([`MirrorEvent::PersonQueue`]).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use tokio::sync::broadcast::error::RecvError;

use crate::app::ServerCopy;
use crate::app::sources::{
    Previews, SourcePreview, SourceTarget, link_host, source_label, web_link,
};
use crate::error::{Error, Result};
use crate::library::LibraryApi;
use crate::mirror::runtime::{Task, spawn};
use crate::mirror::{ConnectionState, MirrorEvent};
use crate::types::ElementAction;
use crate::types::person_follow::{PersonQueueMessage, PersonQueued, PersonQueuedContent};

/// A person's items in the queue.
#[derive(Debug, Clone, PartialEq)]
pub struct PersonQueueGroup {
    /// The person's id in the library.
    pub person: String,
    /// Newest first (posted or released, else found).
    pub items: Vec<PersonQueued>,
}

impl PersonQueueGroup {
    /// The ids of the items not being imported: what "Import All" or "Dismiss All"
    /// acts on.
    pub fn idle_ids(&self) -> Vec<String> {
        (self.items.iter())
            .filter(|item| !item.importing)
            .map(|item| item.id.clone())
            .collect()
    }
}

/// A library's people import queue. Cheap to clone; clones share it. The listener is
/// called on the copy's runtime each time it changes; read it again then.
#[derive(Clone)]
pub struct PersonQueue {
    shared: Arc<Shared>,
}

struct Shared {
    copy: ServerCopy,
    library: String,
    /// What the items' previews load ([`PersonQueue::item_previews`]).
    previews: Previews,
    listener: Arc<dyn Fn() + Send + Sync>,
    state: Mutex<State>,
    follow: Mutex<Option<Task>>,
}

#[derive(Default)]
struct State {
    items: Vec<PersonQueued>,
    /// Read from the server at least once.
    loaded: bool,
    /// Why the last read failed.
    error: Option<String>,
    /// Counts the events and reads applied: what an answer is older than.
    seq: u64,
    /// The `seq` of each queued item's last event.
    touched: HashMap<String, u64>,
    /// The `seq` of the last read.
    read_at: u64,
}

impl State {
    /// Applies a `person_queue` event.
    fn apply(&mut self, message: PersonQueueMessage) {
        self.seq += 1;
        for change in message.items {
            match change.action {
                ElementAction::Deleted => {
                    self.touched.remove(&change.item.id);
                    self.items.retain(|item| item.id != change.item.id);
                }
                _ => {
                    self.touched.insert(change.item.id.clone(), self.seq);
                    put(&mut self.items, change.item);
                }
            }
        }
    }

    /// Takes the queue the server read.
    fn read(&mut self, items: Vec<PersonQueued>) {
        self.seq += 1;
        self.read_at = self.seq;
        self.touched
            .retain(|id, _| items.iter().any(|item| &item.id == id));
        self.items = items;
    }

    /// Applies an import's answer, asked at `asked`: an item it names that is gone
    /// since (imported, dismissed) or changed since (failed) keeps what the events
    /// said; all of them once the queue was read again meanwhile.
    fn answered(&mut self, asked: u64, importing: Vec<PersonQueued>) {
        if self.read_at > asked {
            return;
        }
        for item in importing {
            let changed = self.touched.get(&item.id).is_some_and(|seq| *seq > asked);
            if let Some(known) = self.items.iter_mut().find(|known| known.id == item.id)
                && !changed
            {
                *known = item;
            }
        }
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        if let Some(task) = lock(&self.follow).take() {
            task.abort();
        }
    }
}

impl PersonQueue {
    /// Follows the import queue of `library` on `copy`'s server. `listener` is called
    /// on the copy's runtime.
    pub fn open(
        copy: ServerCopy,
        library: &str,
        listener: impl Fn() + Send + Sync + 'static,
    ) -> PersonQueue {
        let previews = Previews::new(copy.clone(), library);
        let queue = PersonQueue {
            shared: Arc::new(Shared {
                copy,
                library: library.to_owned(),
                previews,
                listener: Arc::new(listener),
                state: Mutex::default(),
                follow: Mutex::default(),
            }),
        };
        queue.follow();
        queue
    }

    pub fn library(&self) -> &str {
        &self.shared.library
    }

    /// Every item, oldest found first.
    pub fn items(&self) -> Vec<PersonQueued> {
        lock(&self.shared.state).items.clone()
    }

    /// How many items wait: the badge's count.
    pub fn count(&self) -> usize {
        lock(&self.shared.state).items.len()
    }

    /// Read from the server at least once.
    pub fn loaded(&self) -> bool {
        lock(&self.shared.state).loaded
    }

    /// Why the last read failed.
    pub fn error(&self) -> Option<String> {
        lock(&self.shared.state).error.clone()
    }

    /// The items by person: the person with the newest find first.
    pub fn groups(&self) -> Vec<PersonQueueGroup> {
        groups(&lock(&self.shared.state).items)
    }

    /// Imports items, in the background on the server: they show `importing`, then
    /// leave the queue once imported, or stay with why they failed.
    pub async fn import(&self, ids: &[String]) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let asked = lock(&self.shared.state).seq;
        let importing = self.shared.api()?.import_person_queued(ids).await?;
        lock(&self.shared.state).answered(asked, importing);
        self.shared.tell();
        Ok(())
    }

    /// An item's picture, through the server and its plugins: its request carries the
    /// headers a site needs.
    pub async fn thumb(&self, item: &PersonQueued) -> Result<Vec<u8>> {
        let request = (item.thumbnail.as_ref())
            .ok_or_else(|| Error::malformed("this item has no picture", None))?;
        self.shared.api()?.process_request_bytes(request).await
    }

    /// What the viewer can show of an item before it is imported, in order, as a found
    /// post's on the person's page ([`crate::app::sources::SourceResult::previews`]):
    /// its photo or video, or each of an album's, asked from the server. They load
    /// through [`Self::previews`]. None for a title (`Metadata`).
    pub async fn item_previews(&self, item: &PersonQueued) -> Result<Vec<SourcePreview>> {
        let PersonQueuedContent::Requests { requests } = &item.content else {
            return Ok(vec![]);
        };
        let target = SourceTarget::Person(item.person.clone());
        (self.shared.previews)
            .of_requests(&item.id, requests, &target)
            .await
    }

    /// What the items' previews load ([`Self::item_previews`]), for a viewer.
    pub fn previews(&self) -> Previews {
        self.shared.previews.clone()
    }

    /// Takes items out of the queue (but those being imported): no check queues them
    /// again.
    pub async fn dismiss(&self, ids: &[String]) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let dismissed = self.shared.api()?.dismiss_person_queued(ids).await?;
        self.shared.change(|items| {
            items.retain(|item| !dismissed.iter().any(|gone| gone.id == item.id));
        });
        Ok(())
    }

    /// Reads the queue from the server, applies its events, and reads it again each
    /// time the copy connects again.
    fn follow(&self) {
        let mirror = self.shared.copy.mirror();
        // Subscribed first: no event is missed while the queue is read.
        let mut events = mirror.subscribe();
        // Read at once when the server can be asked, else once the copy connects.
        let connected = mirror.library_api(&self.shared.library).is_some();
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
                    Ok(MirrorEvent::PersonQueue(message)) if message.library == shared.library => {
                        lock(&shared.state).apply(message);
                        shared.tell();
                    }
                    Ok(MirrorEvent::Connection(ConnectionState::Connected))
                    | Err(RecvError::Lagged(_)) => shared.read().await,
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
    fn api(&self) -> Result<LibraryApi> {
        (self.copy.mirror())
            .library_api(&self.library)
            .ok_or_else(|| Error::Network {
                message: "Connect to the server to use the import queue.".to_owned(),
                path: None,
            })
    }

    async fn read(&self) {
        let read = match self.api() {
            Ok(api) => api.get_person_queue().await,
            Err(error) => Err(error),
        };
        {
            let mut state = lock(&self.state);
            match read {
                Ok(items) => {
                    state.read(items);
                    state.loaded = true;
                    state.error = None;
                }
                Err(error) => state.error = Some(error.to_string()),
            }
        }
        self.tell();
    }

    fn change(&self, change: impl FnOnce(&mut Vec<PersonQueued>)) {
        change(&mut lock(&self.state).items);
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

/// Puts an item in, in place of the one known.
fn put(items: &mut Vec<PersonQueued>, item: PersonQueued) {
    match items.iter_mut().find(|known| known.id == item.id) {
        Some(known) => *known = item,
        None => items.push(item),
    }
}

/// When an item was posted or released, else found: what orders a person's items.
fn when(item: &PersonQueued) -> i64 {
    item.date.unwrap_or(item.found)
}

fn groups(items: &[PersonQueued]) -> Vec<PersonQueueGroup> {
    let mut groups: Vec<PersonQueueGroup> = vec![];
    for item in items {
        match groups.iter_mut().find(|group| group.person == item.person) {
            Some(group) => group.items.push(item.clone()),
            None => groups.push(PersonQueueGroup {
                person: item.person.clone(),
                items: vec![item.clone()],
            }),
        }
    }
    for group in &mut groups {
        group
            .items
            .sort_by_key(|item| std::cmp::Reverse(when(item)));
    }
    let newest = |group: &PersonQueueGroup| group.items.iter().map(|item| item.found).max();
    groups.sort_by_key(|group| std::cmp::Reverse(newest(group)));
    groups
}

/// The page of a queued post on its site, to open in a browser ([`web_link`]); none
/// for a book or a title.
pub fn queued_link(item: &PersonQueued) -> Option<String> {
    match &item.content {
        PersonQueuedContent::Requests { requests } => requests.first().and_then(web_link),
        PersonQueuedContent::Metadata { .. } => None,
    }
}

/// Where a queued post's file is ([`link_host`]); none for a book or a title.
pub fn queued_host(item: &PersonQueued) -> Option<String> {
    match &item.content {
        PersonQueuedContent::Requests { requests } => requests.first().and_then(link_host),
        PersonQueuedContent::Metadata { .. } => None,
    }
}

/// The source that found a queued post, named as on the person's page
/// ([`source_label`]); none for a book or a title, or when its plugin isn't named.
pub fn queued_source(item: &PersonQueued) -> Option<String> {
    match &item.content {
        PersonQueuedContent::Requests { requests } => (requests.iter())
            .find_map(|request| request.plugin_name.as_deref())
            .map(source_label)
            .filter(|name| !name.is_empty()),
        PersonQueuedContent::Metadata { .. } => None,
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::person_follow::PersonQueuedWithAction;

    fn item(id: &str, person: &str, found: i64, date: Option<i64>) -> PersonQueued {
        PersonQueued {
            id: id.into(),
            person: person.into(),
            found,
            date,
            ..Default::default()
        }
    }

    #[test]
    fn a_queued_post_tells_its_source_its_page_and_its_host() {
        use rs_plugin_common_interfaces::request::RsRequest;
        let post = PersonQueued {
            content: PersonQueuedContent::Requests {
                requests: vec![RsRequest {
                    url: "https://cdn.site.example/a.jpg".into(),
                    origin_url: Some("https://site.example/alice/post/1".into()),
                    plugin_name: Some("Site (gallery-dl)".into()),
                    ..Default::default()
                }],
            },
            ..Default::default()
        };
        assert_eq!(
            queued_link(&post).as_deref(),
            Some("https://site.example/alice/post/1")
        );
        assert_eq!(queued_source(&post).as_deref(), Some("Site (gallery-dl)"));
        assert_eq!(queued_host(&post).as_deref(), Some("cdn.site.example"));
        // A request without a web page or a plugin's name: neither.
        let bare = PersonQueued {
            content: PersonQueuedContent::Requests {
                requests: vec![RsRequest {
                    url: "magnet:?xt=urn:btih:0".into(),
                    ..Default::default()
                }],
            },
            ..Default::default()
        };
        assert_eq!((queued_link(&bare), queued_source(&bare)), (None, None));
        assert_eq!(queued_host(&bare), None);
    }

    #[test]
    fn groups_by_person_the_newest_first() {
        let items = [
            item("a1", "alice", 1, Some(10)),
            item("b1", "bob", 2, None),
            item("a2", "alice", 3, Some(30)),
            item("a3", "alice", 3, None),
        ];
        let groups = groups(&items);
        let people: Vec<&str> = groups.iter().map(|g| g.person.as_str()).collect();
        assert_eq!(people, ["alice", "bob"]);
        let alice: Vec<&str> = groups[0].items.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(alice, ["a2", "a1", "a3"]);

        let mut importing = groups[0].clone();
        importing.items[0].importing = true;
        assert_eq!(importing.idle_ids(), ["a1", "a3"]);
    }

    #[test]
    fn applies_the_server_events() {
        let mut state = State::default();
        state.read(vec![item("a", "p", 1, None), item("b", "p", 2, None)]);
        let change = |action, item| PersonQueuedWithAction { action, item };
        let mut importing = item("a", "p", 1, None);
        importing.importing = true;
        state.apply(PersonQueueMessage {
            library: "lib".into(),
            items: vec![
                change(ElementAction::Updated, importing),
                change(ElementAction::Deleted, item("b", "p", 2, None)),
                change(ElementAction::Added, item("c", "q", 3, None)),
            ],
        });
        let ids: Vec<&str> = state.items.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, ["a", "c"]);
        assert!(state.items[0].importing);
    }

    #[test]
    fn an_import_answer_leaves_what_events_said_since() {
        let message = |action, item| PersonQueueMessage {
            library: "lib".into(),
            items: vec![PersonQueuedWithAction { action, item }],
        };
        let importing = |id: &str| PersonQueued {
            importing: true,
            ..item(id, "p", 1, None)
        };
        let mut state = State::default();
        state.read(["a", "b", "c"].map(|id| item(id, "p", 1, None)).to_vec());
        let asked = state.seq;
        // Before the answer: "a" imported, "b" failed.
        state.apply(message(ElementAction::Deleted, item("a", "p", 1, None)));
        let failed = PersonQueued {
            last_error: Some("gone".into()),
            ..item("b", "p", 1, None)
        };
        state.apply(message(ElementAction::Updated, failed));
        state.answered(asked, ["a", "b", "c"].map(importing).to_vec());
        let ids: Vec<&str> = state.items.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, ["b", "c"]);
        assert!(!state.items[0].importing);
        assert_eq!(state.items[0].last_error.as_deref(), Some("gone"));
        assert!(state.items[1].importing);

        // Read again meanwhile: the read is newer than the answer.
        let asked = state.seq;
        state.read(vec![item("c", "p", 1, None)]);
        state.answered(asked, vec![importing("c")]);
        assert!(!state.items[0].importing);
    }
}

#[cfg(all(test, feature = "sqlite"))]
mod live {
    use std::sync::Arc;

    use serde_json::json;

    use super::PersonQueue;
    use crate::Error;
    use crate::app::ServerCopy;
    use crate::mirror::MirrorOptions;
    use crate::mirror::tests::{FakeServer, TempDir, sample_library, server_api, until};

    #[tokio::test]
    async fn follows_the_server_events() {
        let dir = TempDir::new();
        let fake = FakeServer::new(vec![sample_library("lib")]);
        let copy = ServerCopy::open(MirrorOptions::new(dir.0.join("mirror.db")), |_: &_| {})
            .await
            .unwrap();
        let queue = PersonQueue::open(copy.clone(), "lib", || {});
        let server = Arc::clone(&fake);
        copy.connect(async move { Ok::<_, Error>(server_api(server)) });
        until("connected", async || fake.has_event_stream()).await;
        until("read", async || queue.loaded()).await;
        assert_eq!(queue.count(), 0);

        let item = |id: &str| {
            json!({"id": id, "person": "p1", "follow": "f1", "plugin": "ig", "key": id,
                "found": 1, "content": {"type": "requests", "requests": []}})
        };
        fake.send_event(
            "person_queue",
            "personQueue",
            json!({"library": "lib", "items": [{"action": "added", "item": item("q1")},
                {"action": "added", "item": item("q2")}]}),
        );
        until("queued", async || queue.count() == 2).await;
        // Another library's: not this queue's.
        fake.send_event(
            "person_queue",
            "personQueue",
            json!({"library": "other", "items": [{"action": "added", "item": item("q9")}]}),
        );
        fake.send_event(
            "person_queue",
            "personQueue",
            json!({"library": "lib", "items": [{"action": "deleted", "item": item("q1")}]}),
        );
        until("dismissed", async || queue.count() == 1).await;
        assert_eq!(queue.groups()[0].items[0].id, "q2");
    }

    #[tokio::test]
    async fn an_item_previews_its_photos_and_videos_as_a_found_post() {
        use rs_plugin_common_interfaces::request::RsRequest;

        use crate::app::sources::PreviewKind;
        use crate::types::person_follow::{PersonQueued, PersonQueuedContent};

        let dir = TempDir::new();
        let copy = ServerCopy::open(MirrorOptions::new(dir.0.join("mirror.db")), |_: &_| {})
            .await
            .unwrap();
        let queue = PersonQueue::open(copy, "lib", || {});
        let item: PersonQueued = serde_json::from_value(json!({
            "id": "q1", "person": "p1", "follow": "f1", "plugin": "ig", "key": "k", "found": 1,
            "content": {"type": "requests", "requests": [
                {"url": "https://site.example/p/1/", "kind": "photo"},
                {"url": "https://site.example/p/2/", "mime": "video/mp4"},
                {"url": "https://site.example/p/3/", "mime": "application/pdf"},
                // A link that says nothing of what it is: the server can't read it
                // here (not connected), the others are still shown.
                {"url": "https://host.example/d/AB12"},
            ]}
        }))
        .unwrap();

        let previews = queue.item_previews(&item).await.unwrap();
        let shown: Vec<(&str, PreviewKind)> = (previews.iter())
            .map(|preview| (preview.id.as_str(), preview.kind))
            .collect();
        assert_eq!(
            shown,
            [
                ("q1\nhttps://site.example/p/1/", PreviewKind::Image),
                ("q1\nhttps://site.example/p/2/", PreviewKind::Video),
            ]
        );
        // They load through the queue's previews: the server, not connected here.
        let error = queue.previews().image(&previews[0]).await.unwrap_err();
        assert!(!error.to_string().contains("gone"), "{error}");

        // Nothing but a link the server can't read: why.
        let unread = PersonQueued {
            content: PersonQueuedContent::Requests {
                requests: vec![RsRequest::from_url("https://host.example/d/AB12")],
            },
            ..item.clone()
        };
        assert!(queue.item_previews(&unread).await.is_err());

        let title = PersonQueued {
            content: PersonQueuedContent::Metadata {
                result: Default::default(),
            },
            ..item
        };
        assert!(queue.item_previews(&title).await.unwrap().is_empty());
    }
}
