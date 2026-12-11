//! The follows of a person (Found Online on their page: each source's Follow and Auto
//! Import): the server checks a followed source once a day and queues what it finds
//! new ([`PersonFollowMode::Queue`], see [`super::person_queue`]) or adds it at once
//! ([`PersonFollowMode::Import`]). Read from the server when the copy is connected,
//! read again each time it connects again, and kept in line with the server's
//! `person_follows` events, which the copy hands over ([`MirrorEvent::PersonFollows`]).
//! Offline, none show: following needs the server.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use tokio::sync::broadcast::error::RecvError;

use crate::app::ServerCopy;
use crate::error::{Error, Result};
use crate::library::LibraryApi;
use crate::mirror::runtime::{Task, spawn};
use crate::mirror::{ConnectionState, MirrorEvent};
use crate::types::ElementAction;
use crate::types::person_follow::{PersonFollow, PersonFollowMode, PersonFollowsMessage};

/// The follows of a person in a library, by source (a plugin's source id in the
/// person's searches). Cheap to clone; clones share them. The listener is called on
/// the copy's runtime each time they change; read them again then.
#[derive(Clone)]
pub struct PersonFollows {
    shared: Arc<Shared>,
}

struct Shared {
    copy: ServerCopy,
    library: String,
    person: String,
    listener: Arc<dyn Fn() + Send + Sync>,
    state: Mutex<State>,
    follow: Mutex<Option<Task>>,
}

/// A source's follow being changed: no longer once dropped, and the listener told.
struct Changing<'a> {
    shared: &'a Shared,
    source: String,
}

impl Drop for Changing<'_> {
    fn drop(&mut self) {
        lock(&self.shared.state).changing.remove(&self.source);
        self.shared.tell();
    }
}

#[derive(Default)]
struct State {
    follows: HashMap<String, PersonFollow>,
    /// The sources being followed, changed or unfollowed.
    changing: HashSet<String>,
    /// What checks added since [`PersonFollows::take_added`] last asked.
    added: usize,
    /// Counts the events and reads applied: what an answer is older than.
    seq: u64,
    /// The `seq` of each source's last event.
    touched: HashMap<String, u64>,
    /// The `seq` of the last read.
    read_at: u64,
}

impl State {
    /// Applies the server's answer to a change of `source`'s follow asked at `asked`
    /// (its follow, or none): unless an event about it, or a read, came since, which
    /// says newer.
    fn answered(&mut self, asked: u64, source: &str, follow: Option<PersonFollow>) {
        let changed = self.touched.get(source).is_some_and(|seq| *seq > asked);
        if changed || self.read_at > asked {
            return;
        }
        match follow {
            Some(follow) => self.follows.insert(source.to_owned(), follow),
            None => self.follows.remove(source),
        };
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        if let Some(task) = lock(&self.follow).take() {
            task.abort();
        }
    }
}

impl PersonFollows {
    /// Follows the follows of `person` in `library` on `copy`'s server. `listener` is
    /// called on the copy's runtime.
    pub fn open(
        copy: ServerCopy,
        library: &str,
        person: &str,
        listener: impl Fn() + Send + Sync + 'static,
    ) -> PersonFollows {
        let follows = PersonFollows {
            shared: Arc::new(Shared {
                copy,
                library: library.to_owned(),
                person: person.to_owned(),
                listener: Arc::new(listener),
                state: Mutex::default(),
                follow: Mutex::default(),
            }),
        };
        follows.follow();
        follows
    }

    pub fn person(&self) -> &str {
        &self.shared.person
    }

    /// The follow of a source, if it is followed.
    pub fn get(&self, source: &str) -> Option<PersonFollow> {
        lock(&self.shared.state).follows.get(source).cloned()
    }

    /// Whether a source's follow is being changed.
    pub fn changing(&self, source: &str) -> bool {
        lock(&self.shared.state).changing.contains(source)
    }

    /// What the server's checks added since this was last asked (medias or titles):
    /// what the app may tell once.
    pub fn take_added(&self) -> usize {
        std::mem::take(&mut lock(&self.shared.state).added)
    }

    /// Follows a source in `mode` (changing the mode of its follow), or stops (`None`).
    /// Once at a time per source: `Ok` at once while it changes.
    pub async fn set(&self, source: &str, mode: Option<PersonFollowMode>) -> Result<()> {
        let Some(change) = self.start_change(source) else {
            return Ok(());
        };
        let (follow, asked) = {
            let state = lock(&self.shared.state);
            (state.follows.get(source).cloned(), state.seq)
        };
        self.shared.tell();
        let person = &self.shared.person;
        let changed = match self.shared.api() {
            Ok(api) => match (mode, follow) {
                (None, None) => Ok(None),
                (None, Some(follow)) => api.unfollow_person(person, &follow.id).await.map(|_| None),
                (Some(mode), _) => api.follow_person(person, source, mode).await.map(Some),
            },
            Err(error) => Err(error),
        };
        if let Ok(answer) = &changed {
            lock(&self.shared.state).answered(asked, source, answer.clone());
        }
        // Told once the change ends.
        drop(change);
        changed.map(|_| ())
    }

    /// Marks a source as changing, until the guard is dropped (the change ended, or
    /// given up on: its future dropped). None when it is changing already.
    fn start_change(&self, source: &str) -> Option<Changing<'_>> {
        lock(&self.shared.state)
            .changing
            .insert(source.to_owned())
            .then(|| Changing {
                shared: &self.shared,
                source: source.to_owned(),
            })
    }

    /// Reads the follows from the server, applies their events, and reads them again
    /// each time the copy connects again.
    fn follow(&self) {
        let mirror = self.shared.copy.mirror();
        // Subscribed first: no event is missed while the follows are read.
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
                    Ok(MirrorEvent::PersonFollows(message))
                        if message.library == shared.library =>
                    {
                        apply(&mut lock(&shared.state), &shared.person, message);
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
                message: "Connect to the server to follow.".to_owned(),
                path: None,
            })
    }

    async fn read(&self) {
        let Ok(api) = self.api() else {
            return;
        };
        if let Ok(follows) = api.get_person_follows(&self.person).await {
            let mut state = lock(&self.state);
            state.seq += 1;
            state.read_at = state.seq;
            state.follows = (follows.into_iter())
                .map(|follow| (follow.plugin.clone(), follow))
                .collect();
            drop(state);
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

/// Applies a `person_follows` event: the person's follows as it says, and what its
/// checks added.
fn apply(state: &mut State, person: &str, message: PersonFollowsMessage) {
    state.seq += 1;
    for change in message.follows {
        let follow = change.follow;
        if follow.person != person {
            continue;
        }
        state.touched.insert(follow.plugin.clone(), state.seq);
        state.added += change.added.len();
        match change.action {
            ElementAction::Deleted => {
                state.follows.remove(&follow.plugin);
            }
            _ => {
                state.follows.insert(follow.plugin.clone(), follow);
            }
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::person_follow::PersonFollowWithAction;

    #[test]
    fn a_change_s_answer_leaves_what_events_said_since() {
        let follow = |mode| PersonFollow {
            id: "f1".into(),
            person: "p1".into(),
            plugin: "ig".into(),
            mode,
            ..Default::default()
        };
        let event = |action, follow| PersonFollowsMessage {
            library: "lib".into(),
            follows: vec![PersonFollowWithAction {
                action,
                follow,
                added: vec![],
            }],
        };
        let mut state = State::default();
        // Answered with no event meanwhile: the answer.
        let asked = state.seq;
        state.answered(asked, "ig", Some(follow(PersonFollowMode::Queue)));
        assert_eq!(state.follows["ig"].mode, PersonFollowMode::Queue);

        // Another app stopped it before this answer came: stopped.
        let asked = state.seq;
        let stopped = event(ElementAction::Deleted, follow(PersonFollowMode::Queue));
        apply(&mut state, "p1", stopped);
        state.answered(asked, "ig", Some(follow(PersonFollowMode::Import)));
        assert!(!state.follows.contains_key("ig"));
    }

    #[test]
    fn applies_the_events_of_the_person() {
        let follow = |person: &str, plugin: &str| PersonFollow {
            id: format!("{person}-{plugin}"),
            person: person.into(),
            plugin: plugin.into(),
            ..Default::default()
        };
        let change = |action, follow, added: &[&str]| PersonFollowWithAction {
            action,
            follow,
            added: added.iter().map(|id| id.to_string()).collect(),
        };
        let mut state = State::default();
        apply(
            &mut state,
            "p1",
            PersonFollowsMessage {
                library: "lib".into(),
                follows: vec![
                    change(ElementAction::Added, follow("p1", "ig"), &[]),
                    change(ElementAction::Updated, follow("p1", "ol"), &["b1", "b2"]),
                    change(ElementAction::Added, follow("p2", "ig"), &["m9"]),
                ],
            },
        );
        let mut sources: Vec<&String> = state.follows.keys().collect();
        sources.sort();
        assert_eq!(sources, ["ig", "ol"]);
        assert_eq!(state.added, 2);
        apply(
            &mut state,
            "p1",
            PersonFollowsMessage {
                library: "lib".into(),
                follows: vec![change(ElementAction::Deleted, follow("p1", "ig"), &[])],
            },
        );
        assert!(!state.follows.contains_key("ig"));
    }
}

#[cfg(all(test, feature = "sqlite"))]
mod live {
    use super::PersonFollows;
    use crate::app::ServerCopy;
    use crate::mirror::MirrorOptions;
    use crate::mirror::tests::TempDir;

    #[tokio::test]
    async fn a_change_given_up_on_ends() {
        let dir = TempDir::new();
        let copy = ServerCopy::open(MirrorOptions::new(dir.0.join("mirror.db")), |_: &_| {})
            .await
            .unwrap();
        let follows = PersonFollows::open(copy, "lib", "p1", || {});
        // Its future dropped while the server is asked: the guard goes with it.
        let change = follows.start_change("ig").expect("not changing yet");
        assert!(follows.changing("ig"));
        assert!(follows.start_change("ig").is_none(), "once at a time");
        drop(change);
        assert!(!follows.changing("ig"));
        assert!(follows.start_change("ig").is_some());
    }
}
