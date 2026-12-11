//! A library's people import queue (on top of People, and the count on its badge):
//! what the server's follows in `Queue` mode found (a person's new posts, an author's
//! new books), waiting for the user to import or dismiss it
//! ([`crate::LibraryApi::get_person_queue`]). Read from the server when the copy is
//! connected, read again each time it connects again (events missed meanwhile), and
//! kept in line with the server's `person_queue` events, which the copy hands over
//! ([`MirrorEvent::PersonQueue`]).

use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use tokio::sync::broadcast::error::RecvError;

use crate::app::ServerCopy;
use crate::error::{Error, Result};
use crate::library::LibraryApi;
use crate::mirror::runtime::{Task, spawn};
use crate::mirror::{ConnectionState, MirrorEvent};
use crate::types::ElementAction;
use crate::types::person_follow::{PersonQueueMessage, PersonQueued, PersonQueuedContent};
use rs_plugin_common_interfaces::request::{RsRequest, RsRequestStatus};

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
        let queue = PersonQueue {
            shared: Arc::new(Shared {
                copy,
                library: library.to_owned(),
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
        let importing = self.shared.api()?.import_person_queued(ids).await?;
        self.shared.change(|items| {
            for item in importing {
                put(items, item);
            }
        });
        Ok(())
    }

    /// An item's picture, through the server and its plugins, as a found post's: a
    /// site's addresses may need the plugin, and may have expired.
    pub async fn thumb(&self, item: &PersonQueued) -> Result<Vec<u8>> {
        let request = thumb_request(item)
            .ok_or_else(|| Error::malformed("this item has no picture", None))?;
        self.shared.api()?.process_request_bytes(&request).await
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
                        shared.change(|items| apply(items, message));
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
                    state.items = items;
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

/// The request of an item's picture: its post's, with the picture as url.
fn thumb_request(item: &PersonQueued) -> Option<RsRequest> {
    let url = item.thumbnail.clone()?;
    let post = match &item.content {
        PersonQueuedContent::Requests { requests } => requests.first().cloned(),
        PersonQueuedContent::Metadata { .. } => None,
    };
    Some(RsRequest {
        url,
        mime: None,
        filename: None,
        files: None,
        selected_file: None,
        status: RsRequestStatus::Unprocessed,
        ..post.unwrap_or_default()
    })
}

/// Applies a `person_queue` event: deleted items leave, the others are put in.
fn apply(items: &mut Vec<PersonQueued>, message: PersonQueueMessage) {
    for change in message.items {
        match change.action {
            ElementAction::Deleted => items.retain(|item| item.id != change.item.id),
            _ => put(items, change.item),
        }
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
    fn a_picture_is_asked_as_its_post() {
        let mut queued = item("q", "p", 1, None);
        assert!(thumb_request(&queued).is_none());
        queued.thumbnail = Some("https://cdn/t.jpg".into());
        queued.content = PersonQueuedContent::Requests {
            requests: vec![RsRequest {
                url: "https://www.instagram.com/p/A/".into(),
                origin_url: Some("https://www.instagram.com/p/A/".into()),
                ..Default::default()
            }],
        };
        let request = thumb_request(&queued).unwrap();
        assert_eq!(request.url, "https://cdn/t.jpg");
        assert_eq!(
            request.origin_url.as_deref(),
            Some("https://www.instagram.com/p/A/")
        );
    }

    #[test]
    fn applies_the_server_events() {
        let mut items = vec![item("a", "p", 1, None), item("b", "p", 2, None)];
        let change = |action, item| PersonQueuedWithAction { action, item };
        let mut importing = item("a", "p", 1, None);
        importing.importing = true;
        apply(
            &mut items,
            PersonQueueMessage {
                library: "lib".into(),
                items: vec![
                    change(ElementAction::Updated, importing),
                    change(ElementAction::Deleted, item("b", "p", 2, None)),
                    change(ElementAction::Added, item("c", "q", 3, None)),
                ],
            },
        );
        let ids: Vec<&str> = items.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, ["a", "c"]);
        assert!(items[0].importing);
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
}
