//! The queue of the user's changes ([`Action`]): kept in the store with the copy,
//! applied to the copy at once, sent to the server in order when it can be reached.
//! Port of the phone app's `action-queue.ts`.
//!
//! - **Queueing** ([`Mirror::queue`]): under the copy's write lock, the action is
//!   stored, the actions it replaces removed and the copy changed, in one store
//!   transaction; the screens are told as for any change.
//! - **Sending** (`replay`): one runner at a time, while connected, in queue order.
//!   Deletions of medias go together, and so do the same change of several medias
//!   (`update_medias`). An item's actions go one after the other: one waits while an
//!   older one is not done. A library whose passphrase is not set waits: its names are
//!   encrypted when sent. Done or gone (404): removed, the server's answer written. The
//!   server unreachable: kept, without counting. Refused (403, another 4xx): failed.
//!   Another error: counted, failed after [`MAX_ATTEMPTS`]. Actions left for later are
//!   tried again after a growing delay; failed ones at each new connection.
//! - **The sync** writes what the server sends with the waiting actions applied again
//!   ([`super::actions::rebase`]), under the same lock: it never brings back a deleted
//!   media nor undoes a change not sent yet. Once the server deleted a media, a page
//!   read before still leaves it out (`Queue::drop_deleted`).

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use super::actions::{
    Action, ActionCounts, ActionStatus, MAX_ATTEMPTS, PersonChange, QueuedAction, RebasedUndo,
    Undo, rebase, same_link, same_text,
};
use super::store::{Changes, Removal, SyncKind, TitleRating, Written};
use super::{Inner, MAX_RETRY_DELAY, Mirror, MirrorEvent, RETRY_DELAY};
use crate::client::now_ms;
use crate::crypto::Key;
use crate::error::{Error, ErrorKind, Result};
use crate::library::{LibraryApi, MediaItem};
use crate::types::ItemWithRelations;
use crate::types::book::Book;
use crate::types::episode::Episode;
use crate::types::media::Media;
use crate::types::movie::Movie;
use crate::types::person::{Person, PersonForUpdate};
use rs_plugin_common_interfaces::url::RsLink;

/// Actions sent in one request at most: deletions, or one change of several medias.
pub const BATCH: usize = 100;

/// The queue as the mirror holds it: every library's actions, in order, as stored.
#[derive(Default)]
pub(super) struct Queue {
    state: Mutex<QueueState>,
}

#[derive(Default)]
struct QueueState {
    actions: Vec<QueuedAction>,
    /// A runner sends the actions.
    running: bool,
    /// Asked again while running: the runner looks once more before it stops.
    again: bool,
    /// Runs in a row that left actions for later: the delay of the next.
    failures: u32,
    /// A later run is scheduled.
    timer: bool,
    /// The medias the server deleted for this app, by library: with the changes
    /// started once it had ([`super::viewing::ViewingWrites::started`]). A page read
    /// before may still have them.
    deleted: HashMap<String, HashMap<String, u64>>,
}

impl Queue {
    pub(super) fn new(actions: Vec<QueuedAction>) -> Queue {
        Queue {
            state: Mutex::new(QueueState {
                actions,
                ..Default::default()
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, QueueState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Applies the actions waiting in `library`, but `sent`, to what the server sent. A
    /// media whose deletion waits becomes what discarding the deletion puts back, when
    /// newer than the one kept: the sync goes past it meanwhile. Returns the deletions
    /// changed, to store, and the other actions' undo against what the server sent: to
    /// keep for the items the copy takes ([`Queue::accept`]). `key`: the library's
    /// text key, when encrypted and set.
    pub(super) fn rebase(
        &self,
        library: &str,
        changes: &mut Changes,
        sent: &[i64],
        key: Option<&Key>,
    ) -> (Vec<QueuedAction>, Vec<RebasedUndo>) {
        let mut state = self.lock();
        let waiting = state.actions.iter().filter(|a| !sent.contains(&a.id));
        let rebased = rebase(waiting, library, changes, key);
        let mut changed = Vec::new();
        for (id, media) in rebased.left_out {
            let Some(action) = state.actions.iter_mut().find(|a| a.id == id) else {
                continue;
            };
            let kept =
                (action.undo.as_ref())
                    .and_then(Undo::from_json)
                    .and_then(|undo| match undo {
                        Undo::Media { media } => media.item.modified,
                        _ => None,
                    });
            if kept.is_none_or(|kept| media.item.modified.unwrap_or(0) >= kept) {
                action.undo = Undo::Media {
                    media: Box::new(media),
                }
                .to_json();
                changed.push(action.clone());
            }
        }
        (changed, rebased.undos)
    }

    /// Keeps the undo found by [`Queue::rebase`] of the actions whose item the server
    /// sent is `current` ([`Inner::current`]): discarding one puts back what the
    /// server last sent. Returns the actions changed, to store.
    pub(super) fn accept(
        &self,
        current: &HashSet<(SyncKind, String)>,
        undos: Vec<RebasedUndo>,
    ) -> Vec<QueuedAction> {
        let mut state = self.lock();
        let mut changed = Vec::new();
        for (id, kind, item, undo) in undos {
            if !current.contains(&(kind, item)) {
                continue;
            }
            if let Some(action) = state.actions.iter_mut().find(|a| a.id == id) {
                let undo = undo.to_json();
                if action.undo != undo {
                    action.undo = undo;
                    changed.push(action.clone());
                }
            }
        }
        changed
    }

    /// The actions waiting in `library`, not being sent, on an item the server removed
    /// (`removals`): the copy removed it (`written`), or it is a media whose deletion
    /// waits and the removal is not older than the media the deletion keeps (the
    /// store's rule: an item modified after a removal came back since, and stays).
    pub(super) fn gone(&self, library: &str, removals: &[Removal], written: &Written) -> Vec<i64> {
        if removals.is_empty() {
            return Vec::new();
        }
        let state = self.lock();
        (state.actions.iter())
            .filter(|a| a.library == library && a.status != ActionStatus::Sending)
            .filter(|a| {
                let (kind, id) = a.action.target();
                let Some(removal) = removals.iter().find(|r| r.kind == kind && r.id == id) else {
                    return false;
                };
                if written
                    .get(&kind)
                    .is_some_and(|ids| ids.removed.contains(&id))
                {
                    return true;
                }
                let kept = match &a.action {
                    Action::MediaDelete { .. } => a.undo.as_ref().and_then(Undo::from_json),
                    _ => None,
                };
                match kept {
                    Some(Undo::Media { media }) => {
                        (removal.date).is_none_or(|date| media.item.modified.unwrap_or(0) <= date)
                    }
                    _ => false,
                }
            })
            .map(|a| a.id)
            .collect()
    }

    /// Forgets actions the store removed.
    pub(super) fn drop_actions(&self, ids: &[i64]) {
        self.lock().actions.retain(|a| !ids.contains(&a.id));
    }

    /// The media a deletion waiting in `library` keeps, to put back if discarded.
    pub(super) fn deleted_media(&self, library: &str, media: &str) -> Option<MediaItem> {
        let state = self.lock();
        let action = state.actions.iter().find(|a| {
            a.library == library
                && matches!(&a.action, Action::MediaDelete { media: id } if id == media)
        })?;
        match action.undo.as_ref().and_then(Undo::from_json)? {
            Undo::Media { media } => Some(*media),
            _ => None,
        }
    }

    /// Takes out of an item read from the copy what the actions waiting on it did, the
    /// newest first, but those `sent` (the server has them): for the copy's values
    /// that stand in for the server's in what it sent (relations an event or an answer
    /// leaves out, the values `keep_viewing` keeps), so `rebase` makes the actions
    /// again and finds their undo against what the server has.
    pub(super) fn undo_waiting(
        &self,
        library: &str,
        kind: SyncKind,
        id: &str,
        sent: &[i64],
        mut undo: impl FnMut(Undo),
    ) {
        let state = self.lock();
        let waiting = (state.actions.iter().rev()).filter(|a| {
            a.library == library
                && !sent.contains(&a.id)
                && a.action.target() == (kind, id.to_owned())
        });
        for action in waiting {
            if let Some(value) = action.undo.as_ref().and_then(Undo::from_json) {
                undo(value);
            }
        }
    }

    /// The ratings of `library` that actions waiting or failed make, by key.
    pub(super) fn rated(&self, library: &str) -> Vec<String> {
        let state = self.lock();
        (state.actions.iter())
            .filter(|a| a.library == library)
            .filter(|a| matches!(a.action, Action::TitleRating { .. }))
            .map(|a| a.action.target().1)
            .collect()
    }

    /// Drops from a page read from the server since `started` the medias it deleted
    /// for this app after: the page is older than the deletion.
    pub(super) fn drop_deleted(&self, library: &str, changes: &mut Changes, started: u64) {
        let state = self.lock();
        if let Some(deleted) = state.deleted.get(library) {
            (changes.medias)
                .retain(|media| deleted.get(&media.item.id).is_none_or(|at| started >= *at));
        }
    }

    /// Forgets the actions of a removed library (the store removed them with it).
    pub(super) fn forget(&self, library: &str) {
        let mut state = self.lock();
        state.actions.retain(|a| a.library != library);
        state.deleted.remove(library);
    }
}

/// What to do after an attempt.
enum Step {
    /// On with the next actions.
    Next,
    /// These actions wait for a later run; on with the others.
    Later,
    /// The server cannot be reached: stop until a later run.
    Stop,
}

/// How an error of the server counts.
enum Failure {
    /// Not reached, or the user's credentials: not the action's fault.
    Offline,
    /// The server refuses the action: failed at once.
    Refused,
    /// Counted; failed after [`MAX_ATTEMPTS`].
    Retry,
}

fn failure(error: &Error) -> Failure {
    match error {
        Error::Network { .. }
        | Error::Timeout { .. }
        | Error::Unauthorized { .. }
        | Error::Cancelled { .. }
        | Error::PassphraseRequired
        | Error::Transport { status: None, .. } => Failure::Offline,
        Error::Forbidden { .. }
        | Error::Transport {
            status: Some(_), ..
        } => Failure::Refused,
        _ => Failure::Retry,
    }
}

/// The items queued actions change, read from the copy once, then changed in turn.
#[derive(Default)]
struct Items {
    medias: HashMap<String, MediaItem>,
    movies: HashMap<String, ItemWithRelations<Movie>>,
    episodes: HashMap<String, Episode>,
    books: HashMap<String, ItemWithRelations<Book>>,
    ratings: HashMap<String, TitleRating>,
    people: HashMap<String, Person>,
    changed: HashSet<(SyncKind, String)>,
    removed: Vec<Removal>,
    /// The library's text key, when encrypted and set: names compared as texts.
    key: Option<Key>,
}

impl Items {
    async fn read(
        inner: &Inner,
        library: &str,
        ids: HashMap<SyncKind, Vec<String>>,
    ) -> Result<Self> {
        let mut items = Items {
            key: inner.text_key_of(library),
            ..Default::default()
        };
        for (kind, ids) in ids {
            match kind {
                SyncKind::Medias => {
                    for media in inner.stored::<MediaItem>(library, kind, ids).await? {
                        items.medias.insert(media.item.id.clone(), media);
                    }
                }
                SyncKind::Movies => {
                    let movies = inner.stored::<ItemWithRelations<Movie>>(library, kind, ids);
                    for movie in movies.await? {
                        items.movies.insert(movie.item.id.clone(), movie);
                    }
                }
                SyncKind::Episodes => {
                    for episode in inner.stored::<Episode>(library, kind, ids).await? {
                        items.episodes.insert(episode.id(), episode);
                    }
                }
                SyncKind::Books => {
                    let books = inner.stored::<ItemWithRelations<Book>>(library, kind, ids);
                    for book in books.await? {
                        items.books.insert(book.item.id.clone(), book);
                    }
                }
                SyncKind::Ratings => {
                    for rating in inner.stored::<TitleRating>(library, kind, ids).await? {
                        items.ratings.insert(rating.id.clone(), rating);
                    }
                }
                SyncKind::People => {
                    for person in inner.stored::<Person>(library, kind, ids).await? {
                        items.people.insert(person.id.clone(), person);
                    }
                }
                _ => {}
            }
        }
        Ok(items)
    }

    /// The ids of the items `actions` change, by kind.
    fn targets<'a>(
        actions: impl IntoIterator<Item = &'a Action>,
    ) -> HashMap<SyncKind, Vec<String>> {
        let mut ids: HashMap<SyncKind, Vec<String>> = HashMap::new();
        let mut seen = HashSet::new();
        for action in actions {
            let target = action.target();
            if seen.insert(target.clone()) {
                ids.entry(target.0).or_default().push(target.1);
            }
        }
        ids
    }

    /// Makes an action's change; returns how to undo it (`None`: the copy does not
    /// have its item).
    fn apply(&mut self, action: &Action, at: i64) -> Option<Undo> {
        let (kind, id) = action.target();
        let undo = match kind {
            SyncKind::Medias if matches!(action, Action::MediaDelete { .. }) => {
                let media = self.medias.remove(&id)?;
                self.changed.remove(&(kind, id.clone()));
                self.removed.push(Removal {
                    kind,
                    id,
                    date: None,
                });
                return Some(Undo::Media {
                    media: Box::new(media),
                });
            }
            SyncKind::Medias => action.apply_media(self.medias.get_mut(&id)?),
            SyncKind::Movies => action.apply_movie(&mut self.movies.get_mut(&id)?.item, at),
            SyncKind::Episodes => action.apply_episode(self.episodes.get_mut(&id)?, at),
            SyncKind::Books => action.apply_book(self.books.get_mut(&id)?),
            SyncKind::People => action.apply_person(self.people.get_mut(&id)?, self.key.as_ref()),
            // A title the copy has no rating of gets one: undone, it goes.
            SyncKind::Ratings => match self.ratings.get_mut(&id) {
                Some(rating) => action.apply_rating(rating),
                None => {
                    let rating = action.new_rating()?;
                    self.removed.retain(|r| !(r.kind == kind && r.id == id));
                    self.ratings.insert(id.clone(), rating);
                    Some(Undo::Rating(None))
                }
            },
            _ => None,
        };
        self.changed.insert((kind, id));
        undo
    }

    /// Puts back what an action changed.
    fn undo(&mut self, action: &Action, undo: Undo) {
        let (kind, id) = action.target();
        match (kind, undo) {
            (SyncKind::Medias, Undo::Media { media }) => {
                self.removed.retain(|r| !(r.kind == kind && r.id == id));
                self.medias.insert(id.clone(), *media);
            }
            (SyncKind::Medias, undo) => match self.medias.get_mut(&id) {
                Some(media) => undo.undo_media(media),
                None => return,
            },
            (SyncKind::Movies, undo) => match self.movies.get_mut(&id) {
                Some(movie) => undo.undo_movie(&mut movie.item),
                None => return,
            },
            (SyncKind::Episodes, undo) => match self.episodes.get_mut(&id) {
                Some(episode) => undo.undo_episode(episode),
                None => return,
            },
            (SyncKind::Books, undo) => match self.books.get_mut(&id) {
                Some(book) => undo.undo_book(book),
                None => return,
            },
            (SyncKind::People, undo) => match self.people.get_mut(&id) {
                Some(person) => undo.undo_person(person),
                None => return,
            },
            (SyncKind::Ratings, Undo::Rating(before)) => match before {
                Some(before) => match self.ratings.get_mut(&id) {
                    Some(rating) => rating.rating = f64::from(before),
                    None => return,
                },
                // There was none: it goes.
                None => {
                    if self.ratings.remove(&id).is_some() {
                        self.changed.remove(&(kind, id.clone()));
                        self.removed.push(Removal {
                            kind,
                            id,
                            date: None,
                        });
                    }
                    return;
                }
            },
            _ => return,
        }
        self.changed.insert((kind, id));
    }

    fn into_changes(self) -> Changes {
        let Items {
            medias,
            movies,
            episodes,
            books,
            ratings,
            people,
            changed,
            removed,
            key: _,
        } = self;
        let changed = |kind, id: &String| changed.contains(&(kind, id.clone()));
        Changes {
            medias: (medias.into_iter())
                .filter(|(id, _)| changed(SyncKind::Medias, id))
                .map(|(_, media)| media)
                .collect(),
            movies: (movies.into_iter())
                .filter(|(id, _)| changed(SyncKind::Movies, id))
                .map(|(_, movie)| movie)
                .collect(),
            episodes: (episodes.into_iter())
                .filter(|(id, _)| changed(SyncKind::Episodes, id))
                .map(|(_, episode)| episode)
                .collect(),
            books: (books.into_iter())
                .filter(|(id, _)| changed(SyncKind::Books, id))
                .map(|(_, book)| book)
                .collect(),
            ratings: (ratings.into_iter())
                .filter(|(id, _)| changed(SyncKind::Ratings, id))
                .map(|(_, rating)| rating)
                .collect(),
            people: (people.into_iter())
                .filter(|(id, _)| changed(SyncKind::People, id))
                .map(|(_, person)| person)
                .collect(),
            removed,
            ..Default::default()
        }
    }
}

impl Mirror {
    /// Queues changes of the user's in `library`, in order: the copy changes at once
    /// (told as any change), and the server gets them when it can be reached, now if
    /// connected. A newer value of a field replaces one not sent yet
    /// ([`Action::replaces`]); a deletion drops what waits for its media. Works offline;
    /// the actions stay across restarts.
    pub async fn queue(&self, library: &str, actions: Vec<Action>) -> Result<()> {
        self.inner.queue_actions(library, actions).await
    }

    /// Deletes medias, with their files: gone from the copy at once, deleted on the
    /// server when it can be reached ([`Self::queue`]).
    pub async fn remove_medias(&self, library: &str, medias: &[String]) -> Result<()> {
        let actions = (medias.iter())
            .map(|media| Action::MediaDelete {
                media: media.clone(),
            })
            .collect();
        self.queue(library, actions).await
    }

    /// The actions not sent yet, or failed, in the order they are sent: of one library,
    /// or of all.
    pub fn actions(&self, library: Option<&str>) -> Vec<QueuedAction> {
        (self.inner.queue.lock().actions.iter())
            .filter(|a| library.is_none_or(|l| a.library == l))
            .cloned()
            .collect()
    }

    /// How many actions wait and how many failed: in one library, or in all.
    pub fn pending(&self, library: Option<&str>) -> ActionCounts {
        let state = self.inner.queue.lock();
        let mut counts = ActionCounts::default();
        for action in (state.actions.iter()).filter(|a| library.is_none_or(|l| a.library == l)) {
            match action.status {
                ActionStatus::Failed => counts.failed += 1,
                _ => counts.pending += 1,
            }
        }
        counts
    }

    /// The status of the actions on one item: failed when one failed, else pending
    /// when one waits, else `None`. `id` as in [`Action::target`].
    pub fn item_status(&self, library: &str, kind: SyncKind, id: &str) -> Option<ActionStatus> {
        let state = self.inner.queue.lock();
        let mut found = None;
        for action in state.actions.iter().filter(|a| a.library == library) {
            let (target_kind, target) = action.action.target();
            if target_kind == kind && target == id {
                match action.status {
                    ActionStatus::Failed => return Some(ActionStatus::Failed),
                    status => found = Some(status),
                }
            }
        }
        found
    }

    /// Sends a failed action again (now if connected).
    pub async fn retry(&self, id: i64) -> Result<()> {
        self.inner.retry(|a| a.id == id).await
    }

    /// Sends the failed actions again: of one library, or of all.
    pub async fn retry_failed(&self, library: Option<&str>) -> Result<()> {
        self.inner
            .retry(|a| library.is_none_or(|l| a.library == l))
            .await
    }

    /// Drops an action not being sent, and puts back in the copy what it changed: a
    /// deleted media comes back, a tag added goes away, a rating or a name is the one
    /// before.
    pub async fn discard(&self, id: i64) -> Result<()> {
        self.inner.discard(|a| a.id == id).await
    }

    /// Discards the failed actions: of one library, or of all.
    pub async fn discard_failed(&self, library: Option<&str>) -> Result<()> {
        self.inner
            .discard(|a| a.status == ActionStatus::Failed && library.is_none_or(|l| a.library == l))
            .await
    }
}

impl Inner {
    pub(super) async fn queue_actions(
        self: &Arc<Self>,
        library: &str,
        actions: Vec<Action>,
    ) -> Result<()> {
        if actions.is_empty() {
            return Ok(());
        }
        if self.library(library).is_none() {
            return Err(Error::NotFound {
                message: format!("no library {library} in the local copy"),
                path: None,
            });
        }
        if actions.iter().any(Action::is_viewing) {
            // A change of what the user watched started: a refresh page read before
            // is read again (`ViewingWrites`).
            drop(self.viewing.begin());
        }
        let written = {
            let _write = self.viewing.write.lock().await;
            let now = now_ms();
            let mut items = Items::read(self, library, Items::targets(&actions)).await?;
            let older: Vec<QueuedAction> = (self.queue.lock().actions.iter())
                .filter(|old| old.library == library && old.status != ActionStatus::Sending)
                .cloned()
                .collect();
            let mut replaced: Vec<i64> = Vec::new();
            let mut queued: Vec<QueuedAction> = Vec::new();
            for action in actions {
                let mut undo = items.apply(&action, now);
                // It puts back what was before the actions it replaces, the newest
                // first: discarding it gives what was before the oldest.
                for old in older
                    .iter()
                    .rev()
                    .filter(|old| action.replaces(&old.action))
                {
                    if !replaced.contains(&old.id) {
                        replaced.push(old.id);
                    }
                    let old_undo = old.undo.as_ref().and_then(Undo::from_json);
                    if let (Some(Undo::Person(newer)), Some(Undo::Person(older))) =
                        (undo.as_mut(), old_undo.clone())
                    {
                        // Only its values: another update made meanwhile keeps its own.
                        newer.keep_older(older);
                    } else if old.action.name() == action.name() {
                        undo = old_undo.or(undo);
                    } else if let (Some(Undo::Media { media }), Some(old_undo)) =
                        (undo.as_mut(), old_undo)
                    {
                        // A deletion: the media it keeps without the other change.
                        old_undo.undo_media(media);
                    }
                }
                queued.push(QueuedAction {
                    id: 0,
                    library: library.to_owned(),
                    action,
                    status: ActionStatus::Pending,
                    attempts: 0,
                    created: now,
                    attempted: None,
                    error: None,
                    undo: undo.and_then(|undo| undo.to_json()),
                });
            }
            let generation = self.generation(library).await?;
            let (ids, written) = (self.store)
                .queue_actions(
                    library,
                    generation,
                    queued.clone(),
                    replaced.clone(),
                    items.into_changes(),
                )
                .await?;
            let mut state = self.queue.lock();
            state.actions.retain(|a| !replaced.contains(&a.id));
            for (mut action, id) in queued.into_iter().zip(ids) {
                action.id = id;
                state.actions.push(action);
            }
            written
        };
        self.told(library, written).await?;
        self.emit(MirrorEvent::Actions {
            library: library.to_owned(),
        });
        self.replay();
        Ok(())
    }

    /// Makes failed actions matching `select` pending again, then sends them.
    pub(super) async fn retry(
        self: &Arc<Self>,
        select: impl Fn(&QueuedAction) -> bool,
    ) -> Result<()> {
        let libraries = self
            .update(|action| {
                if action.status != ActionStatus::Failed || !select(action) {
                    return false;
                }
                action.status = ActionStatus::Pending;
                action.attempts = 0;
                action.error = None;
                true
            })
            .await?;
        for library in libraries {
            self.emit(MirrorEvent::Actions { library });
        }
        self.replay();
        Ok(())
    }

    /// Changes the actions `change` says it changed (`true`), in memory and in the
    /// store; returns their libraries.
    async fn update(
        &self,
        mut change: impl FnMut(&mut QueuedAction) -> bool,
    ) -> Result<Vec<String>> {
        let _write = self.viewing.write.lock().await;
        let changed: Vec<QueuedAction> = {
            let mut state = self.queue.lock();
            (state.actions.iter_mut())
                .filter_map(|action| change(action).then(|| action.clone()))
                .collect()
        };
        let mut libraries: Vec<String> = changed.iter().map(|a| a.library.clone()).collect();
        libraries.dedup();
        if !changed.is_empty() {
            self.store.update_actions(changed).await?;
        }
        Ok(libraries)
    }

    /// Drops the actions matching `select` that are not being sent, and puts back what
    /// they changed. The actions kept that change the same items are made again from
    /// what was before them all, so their own undo stays right. Then sends what waited
    /// behind the dropped ones.
    async fn discard(self: &Arc<Self>, select: impl Fn(&QueuedAction) -> bool) -> Result<()> {
        let mut told = Vec::new();
        {
            // Held until they are gone: the runner marks actions as being sent under
            // it too (`next_batch`), so none of these starts meanwhile.
            let _write = self.viewing.write.lock().await;
            let chosen: Vec<QueuedAction> = (self.queue.lock().actions.iter())
                .filter(|a| a.status != ActionStatus::Sending && select(a))
                .cloned()
                .collect();
            let mut libraries: Vec<String> = chosen.iter().map(|a| a.library.clone()).collect();
            libraries.sort();
            libraries.dedup();
            for library in libraries {
                let dropped: Vec<&QueuedAction> =
                    chosen.iter().filter(|a| a.library == library).collect();
                let ids: Vec<i64> = dropped.iter().map(|a| a.id).collect();
                let targets: HashSet<_> = dropped.iter().map(|a| a.action.target()).collect();
                let kept: Vec<QueuedAction> = (self.queue.lock().actions.iter())
                    .filter(|a| {
                        a.library == library
                            && !ids.contains(&a.id)
                            && targets.contains(&a.action.target())
                    })
                    .cloned()
                    .collect();
                let read = Items::targets(dropped.iter().map(|a| &a.action));
                let mut items = Items::read(self, &library, read).await?;
                // The newest first: each puts back what was before it.
                let mut all: Vec<&QueuedAction> = dropped.iter().copied().chain(&kept).collect();
                all.sort_by_key(|a| a.id);
                for action in all.iter().rev() {
                    if let Some(undo) = action.undo.as_ref().and_then(Undo::from_json) {
                        items.undo(&action.action, undo);
                    }
                }
                let undos: HashMap<i64, Option<serde_json::Value>> = (kept.iter())
                    .map(|a| {
                        let undo = items.apply(&a.action, a.created);
                        (a.id, undo.and_then(|undo| undo.to_json()))
                    })
                    .collect();
                let generation = self.generation(&library).await?;
                let written = (self.store)
                    .remove_actions(&library, generation, ids.clone(), items.into_changes())
                    .await?;
                let redone: Vec<QueuedAction> = {
                    let mut state = self.queue.lock();
                    state.actions.retain(|a| !ids.contains(&a.id));
                    (state.actions.iter_mut())
                        .filter_map(|a| {
                            a.undo = undos.get(&a.id)?.clone();
                            Some(a.clone())
                        })
                        .collect()
                };
                if !redone.is_empty() {
                    self.store.update_actions(redone).await?;
                }
                told.push((library, written));
            }
        }
        for (library, written) in told {
            self.told(&library, written).await?;
            self.emit(MirrorEvent::Actions { library });
        }
        self.replay();
        Ok(())
    }

    /// Sends the waiting actions in the background, unless a runner does already.
    /// Nothing while not connected: the next connection starts it.
    pub(super) fn replay(self: &Arc<Self>) {
        if self.lock().connection.is_none() {
            return;
        }
        {
            let mut state = self.queue.lock();
            if !(state.actions.iter()).any(|a| a.status == ActionStatus::Pending) {
                return;
            }
            if state.running {
                state.again = true;
                return;
            }
            state.running = true;
            state.again = false;
        }
        let inner = self.clone();
        self.runtime
            .spawn(Box::pin(async move { inner.run_replay().await }));
    }

    /// At each new connection: the failed actions are tried again with the others.
    pub(super) async fn reconnected(self: &Arc<Self>) {
        let _ = self.retry(|_| true).await;
        self.replay();
    }

    async fn run_replay(self: Arc<Self>) {
        loop {
            let mut later = false;
            let mut skipped: HashSet<i64> = HashSet::new();
            while let Some((api, batch)) = self.next_batch(&skipped).await {
                let ids: Vec<i64> = batch.iter().map(|a| a.id).collect();
                match self.attempt(&api, &batch).await {
                    Step::Next => {}
                    Step::Later => {
                        later = true;
                        skipped.extend(ids);
                    }
                    Step::Stop => {
                        later = true;
                        break;
                    }
                }
            }
            let again = {
                let mut state = self.queue.lock();
                if state.again {
                    state.again = false;
                    true
                } else {
                    state.running = false;
                    if !later {
                        state.failures = 0;
                    }
                    false
                }
            };
            if !again {
                if later {
                    self.schedule_replay();
                }
                return;
            }
        }
    }

    /// Runs the replay again after a delay that grows with each run in a row that left
    /// actions for later.
    fn schedule_replay(self: &Arc<Self>) {
        let failures = {
            let mut state = self.queue.lock();
            state.failures = state.failures.saturating_add(1);
            if state.timer {
                return;
            }
            state.timer = true;
            state.failures
        };
        let delay = RETRY_DELAY
            .saturating_mul(1 << (failures - 1).min(16))
            .min(MAX_RETRY_DELAY);
        // Weak: a pending run does not keep a dropped mirror alive.
        let inner = Arc::downgrade(self);
        let sleep = self.runtime.sleep(delay);
        self.runtime.spawn(Box::pin(async move {
            sleep.await;
            if let Some(inner) = inner.upgrade() {
                inner.queue.lock().timer = false;
                inner.replay();
            }
        }));
    }

    /// The library's connection when its actions can be sent: connected, and its
    /// passphrase set if it is encrypted (names are encrypted when sent).
    fn ready_api(&self, library: &str) -> Option<LibraryApi> {
        let state = self.lock();
        let api = state.connection.as_ref()?.apis.get(library)?.clone();
        let crypt = state.libraries.iter().find(|l| l.id == library)?.crypt == Some(true);
        (!crypt || state.text_keys.contains_key(library)).then_some(api)
    }

    /// The next actions to send, marked as being sent: the first pending one not
    /// `skipped` whose library is ready and that is the oldest of its item, with the
    /// next ones of its library that go in the same request (deletions; the same change
    /// of other medias). An item's actions go one after the other: one waits while an
    /// older one is left for later, or failed until retried or discarded.
    async fn next_batch(&self, skipped: &HashSet<i64>) -> Option<(LibraryApi, Vec<QueuedAction>)> {
        // Under the copy's write lock: an action discarded or replaced never starts
        // while it goes.
        let _write = self.viewing.write.lock().await;
        // Only the oldest action of an item goes: the others wait for it to be done,
        // or discarded.
        let pending: Vec<QueuedAction> = {
            let state = self.queue.lock();
            let mut items = HashSet::new();
            (state.actions.iter())
                .filter(|a| items.insert((a.library.as_str(), a.action.target())))
                .filter(|a| a.status == ActionStatus::Pending && !skipped.contains(&a.id))
                .cloned()
                .collect()
        };
        let mut ready: HashMap<String, Option<LibraryApi>> = HashMap::new();
        let mut first = None;
        for (index, action) in pending.iter().enumerate() {
            let api = (ready.entry(action.library.clone()))
                .or_insert_with(|| self.ready_api(&action.library))
                .clone();
            if let Some(api) = api {
                first = Some((index, api));
                break;
            }
        }
        let (index, api) = first?;
        let lead = &pending[index];
        let delete = matches!(lead.action, Action::MediaDelete { .. });
        let update = lead
            .action
            .media_update()
            .and_then(|u| serde_json::to_value(u).ok());
        let mut batch = vec![lead.clone()];
        if delete || update.is_some() {
            // Each the oldest of its media: no action in between changes it.
            for action in pending[index + 1..]
                .iter()
                .filter(|a| a.library == lead.library)
            {
                if batch.len() >= BATCH {
                    break;
                }
                let same = if delete {
                    matches!(action.action, Action::MediaDelete { .. })
                } else {
                    action.action.name() == lead.action.name()
                        && (action.action.media_update()).and_then(|u| serde_json::to_value(u).ok())
                            == update
                };
                if same {
                    batch.push(action.clone());
                }
            }
        }
        let mut state = self.queue.lock();
        let ids: HashSet<i64> = batch.iter().map(|a| a.id).collect();
        let mut marked = HashSet::new();
        for action in state.actions.iter_mut() {
            if ids.contains(&action.id) && action.status == ActionStatus::Pending {
                action.status = ActionStatus::Sending;
                marked.insert(action.id);
            }
        }
        // Discarded or replaced since they were read: not sent.
        batch.retain(|a| marked.contains(&a.id));
        (!batch.is_empty()).then_some((api, batch))
    }

    /// Sends a batch and keeps what happened.
    async fn attempt(self: &Arc<Self>, api: &LibraryApi, batch: &[QueuedAction]) -> Step {
        let library = api.id().to_owned();
        let ids: Vec<i64> = batch.iter().map(|a| a.id).collect();
        self.emit(MirrorEvent::Actions {
            library: library.clone(),
        });
        // A refresh page read before the server has the change must not undo it.
        let viewing = batch[0].action.is_viewing().then(|| self.viewing.begin());
        let result = match self.send(api, batch).await {
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(Answers::default()),
            result => result,
        };
        let step = match result {
            Ok(answers) => match self.sent(&library, &ids, answers).await {
                Ok(()) => Step::Next,
                Err(_) => {
                    self.set_pending(&ids, None);
                    Step::Stop
                }
            },
            Err(error) => {
                let failure = failure(&error);
                if let Failure::Offline = failure {
                    self.set_pending(&ids, Some(error.to_string()));
                    Step::Stop
                } else {
                    let message = error.to_string();
                    let now = now_ms();
                    let refused = matches!(failure, Failure::Refused);
                    let kept = self
                        .update(|action| {
                            if !ids.contains(&action.id) {
                                return false;
                            }
                            action.attempts = action.attempts.saturating_add(1);
                            action.attempted = Some(now);
                            action.error = Some(message.clone());
                            action.status = if refused || action.attempts >= MAX_ATTEMPTS {
                                ActionStatus::Failed
                            } else {
                                ActionStatus::Pending
                            };
                            true
                        })
                        .await;
                    match kept {
                        Ok(_) if refused => Step::Next,
                        Ok(_) => Step::Later,
                        Err(_) => {
                            self.set_pending(&ids, None);
                            Step::Stop
                        }
                    }
                }
            }
        };
        drop(viewing);
        self.emit(MirrorEvent::Actions { library });
        step
    }

    /// Back to pending in memory only: the store has them pending already.
    fn set_pending(&self, ids: &[i64], error: Option<String>) {
        let mut state = self.queue.lock();
        for action in state.actions.iter_mut().filter(|a| ids.contains(&a.id)) {
            action.status = ActionStatus::Pending;
            if error.is_some() {
                action.error = error.clone();
            }
        }
    }

    /// Sends a batch ([`Self::next_batch`]): the server's answer for changes of medias
    /// or of a book.
    async fn send(&self, api: &LibraryApi, batch: &[QueuedAction]) -> Result<Answers> {
        let medias = || -> Vec<String> { batch.iter().map(|a| a.action.target().1).collect() };
        match &batch[0].action {
            Action::MediaDelete { .. } => {
                api.remove_medias(&medias()).await?;
            }
            Action::MediaProgress { media, progress } => {
                api.set_media_progress(media, *progress).await?;
            }
            Action::MovieWatched { movie, date } => {
                api.set_movie_watched(movie, date.unwrap_or(0)).await?;
            }
            Action::MovieProgress { movie, progress } => {
                api.set_movie_progress(movie, *progress).await?;
            }
            Action::EpisodeWatched {
                serie,
                season,
                number,
                date,
            } => {
                (api.set_episode_watched(serie, *season, *number, date.unwrap_or(0))).await?;
            }
            Action::EpisodeProgress {
                serie,
                season,
                number,
                progress,
            } => {
                (api.set_episode_progress(serie, *season, *number, *progress)).await?;
            }
            Action::BookWatched { book, date } => {
                api.set_book_watched(book, date.unwrap_or(0)).await?;
            }
            // The answer is written before the action goes: a sync page read before
            // it cannot undo the change.
            Action::TitleRating { kind, id, rating } => {
                let rating = api.set_rating(kind, id, f64::from(*rating)).await?;
                return Ok(Answers {
                    ratings: TitleRating::from_server(rating).into_iter().collect(),
                    ..Default::default()
                });
            }
            // The server's answer has the book's relations, but its event that follows
            // has none: the copy keeps its own (`keep_relations`). The answer is
            // written before the action goes: a sync page read before it cannot
            // undo the change.
            action @ (Action::BookAddTags { book, .. }
            | Action::BookRemoveTags { book, .. }
            | Action::BookAddPeople { book, .. }
            | Action::BookRemovePeople { book, .. }
            | Action::BookSerie { book, .. }) => {
                let update = action.book_update().ok_or_else(|| {
                    Error::transport(format!("cannot send a {} action", action.name()))
                })?;
                let book = api.update_book(book, &update).await?;
                return Ok(Answers {
                    books: vec![book],
                    ..Default::default()
                });
            }
            // Written like a book's answer: before the action goes.
            Action::PersonUpdate { person, data } => {
                let before = (batch[0].undo.as_ref())
                    .and_then(Undo::from_json)
                    .and_then(|undo| undo.person().cloned());
                let update = self.person_to_send(api, data, before.as_ref()).await?;
                let person = api.update_person(person, &update).await?;
                return Ok(Answers {
                    people: vec![person],
                    ..Default::default()
                });
            }
            action => {
                let mut update = action.media_update().ok_or_else(|| {
                    Error::transport(format!("cannot send a {} action", action.name()))
                })?;
                if let Some(name) = update.name.take() {
                    update.name = Some(self.text_to_send(api, name)?);
                }
                if let Some(description) = update.description.take() {
                    update.description = Some(self.text_to_send(api, description)?);
                }
                let medias = api.update_medias(&medias(), &update).await?;
                return Ok(Answers {
                    medias,
                    ..Default::default()
                });
            }
        }
        Ok(Answers::default())
    }

    /// A name or a description as the server keeps it: encrypted with the library's
    /// text key in an encrypted library. Empty text goes as it is: it hides nothing,
    /// and read back it must stay empty (an encrypted empty text is not revealed).
    fn text_to_send(&self, api: &LibraryApi, name: String) -> Result<String> {
        if !api.is_encrypted() || name.is_empty() {
            return Ok(name);
        }
        let key =
            (self.lock().text_keys.get(api.id()).copied()).ok_or(Error::PassphraseRequired)?;
        Ok(redseat_crypto::encrypt_text(&key, &name)?)
    }

    /// The text key of `library`, when it is encrypted and its passphrase set.
    pub(super) fn text_key_of(&self, library: &str) -> Option<Key> {
        self.lock().text_keys.get(library).copied()
    }

    /// A person's change as the server takes it. In an encrypted library the names and
    /// the links' platform and id are encrypted; a name or a link to remove is sent as
    /// `before` (the person as the server last sent it, the action's undo) keeps it,
    /// and one it has already is not added again; a pasted URL is read by the server's
    /// plugins first, and its link added encrypted.
    async fn person_to_send(
        &self,
        api: &LibraryApi,
        change: &PersonChange,
        before: Option<&Person>,
    ) -> Result<PersonForUpdate> {
        let mut update = change.update();
        if !api.is_encrypted() {
            return Ok(update);
        }
        let key = self
            .text_key_of(api.id())
            .ok_or(Error::PassphraseRequired)?;
        let encrypt = |text: &str| -> Result<String> { self.text_to_send(api, text.to_owned()) };
        let encrypt_link = |link: &RsLink| -> Result<RsLink> {
            Ok(RsLink {
                platform: encrypt(&link.platform)?,
                id: encrypt(&link.id)?,
                ..link.clone()
            })
        };
        let alts = before.and_then(|p| p.alt.clone()).unwrap_or_default();
        let socials = before.and_then(|p| p.socials.clone()).unwrap_or_default();
        if let Some(name) = update.name.take() {
            update.name = Some(encrypt(&name)?);
        }
        // The server can't tell an encrypted name from another: it gets the names as
        // they end up, in its order (replaced, added, then removed).
        let removed_alts = update.remove_alts.take();
        let is_removed = |alt: &str| {
            (removed_alts.iter().flatten()).any(|removed| same_text(Some(&key), removed, alt))
        };
        if let Some(mut alt) = update.alt.take() {
            for added in update.add_alts.take().into_iter().flatten() {
                if !alt.contains(&added) {
                    alt.push(added);
                }
            }
            alt.retain(|alt| !is_removed(alt));
            update.alt = Some(alt.iter().map(|a| encrypt(a)).collect::<Result<_>>()?);
        } else {
            if let Some(added) = update.add_alts.take() {
                let mut sent: Vec<&String> = Vec::new();
                for alt in &added {
                    let stored = alts.iter().any(|s| same_text(Some(&key), s, alt));
                    if !stored && !is_removed(alt) && !sent.contains(&alt) {
                        sent.push(alt);
                    }
                }
                update.add_alts = Some(
                    sent.into_iter()
                        .map(|a| encrypt(a))
                        .collect::<Result<_>>()?,
                );
            }
            if let Some(removed) = &removed_alts {
                update.remove_alts = Some(stored_matches(&alts, removed, |stored, alt| {
                    same_text(Some(&key), stored, alt)
                }));
            }
        }
        let mut added = update.add_socials.take().unwrap_or_default();
        if let Some(url) = update.add_social_url.take() {
            added.push(api.parse_url(&url).await?);
        }
        if !added.is_empty() {
            let removed = update.remove_socials.as_deref().unwrap_or_default();
            let mut sent: Vec<&RsLink> = Vec::new();
            for link in &added {
                let stored = socials.iter().any(|s| same_link(Some(&key), s, link));
                let gone = removed.iter().any(|r| same_link(None, r, link));
                if !stored && !gone && !sent.iter().any(|s| same_link(None, s, link)) {
                    sent.push(link);
                }
            }
            update.add_socials = Some(sent.into_iter().map(encrypt_link).collect::<Result<_>>()?);
        }
        if let Some(removed) = update.remove_socials.take() {
            update.remove_socials = Some(stored_matches(&socials, &removed, |stored, link| {
                same_link(Some(&key), stored, link)
            }));
        }
        Ok(update)
    }

    /// Removes actions the server has: the medias it answered are written to the copy
    /// (their relations as the copy has them), and the book it answered (with its
    /// relations, the user's watched date as the copy has it), with the actions still
    /// waiting applied. Their newer date keeps an older page of a sync from undoing
    /// the change.
    async fn sent(&self, library: &str, ids: &[i64], answers: Answers) -> Result<()> {
        let Answers {
            medias: answers,
            books,
            ratings,
            people,
        } = answers;
        let written = {
            let _write = self.viewing.write.lock().await;
            // The server's rating and person, without the actions still waiting:
            // `rebase` makes them again.
            let mut changes = Changes {
                ratings,
                people,
                ..Default::default()
            };
            if !books.is_empty() {
                let wanted = books.iter().map(|b| b.item.id.clone()).collect();
                let stored: HashMap<String, ItemWithRelations<Book>> = (self
                    .stored::<ItemWithRelations<Book>>(library, SyncKind::Books, wanted)
                    .await?
                    .into_iter())
                .map(|book| (book.item.id.clone(), book))
                .collect();
                for mut book in books {
                    let id = book.item.id.clone();
                    // The copy's watched date, and its relations if the answer has
                    // none, without what the actions still waiting did.
                    let from_copy = book.relations.is_none();
                    if let Some(stored) = stored.get(&id) {
                        book.item.watched = stored.item.watched;
                        if from_copy {
                            book.relations = stored.relations.clone();
                        }
                    }
                    (self.queue).undo_waiting(library, SyncKind::Books, &id, ids, |undo| {
                        if from_copy || matches!(undo, Undo::Watched(_)) {
                            undo.undo_book(&mut book)
                        }
                    });
                    changes.books.push(book);
                }
            }
            if !answers.is_empty() {
                let wanted = answers.iter().map(|m| m.id.clone()).collect();
                let stored: HashMap<String, MediaItem> = (self
                    .stored::<MediaItem>(library, SyncKind::Medias, wanted)
                    .await?
                    .into_iter())
                .map(|media| (media.item.id.clone(), media))
                .collect();
                // The answer has no relations: the copy's, without what the actions
                // still waiting did. A media whose deletion was queued meanwhile is not
                // in the copy: the deletion's media stands in, and `rebase` makes the
                // answer what discarding the deletion puts back.
                for answer in answers {
                    let media = (stored.get(&answer.id).cloned())
                        .or_else(|| self.queue.deleted_media(library, &answer.id));
                    let Some(mut media) = media else {
                        continue;
                    };
                    (self.queue).undo_waiting(library, SyncKind::Medias, &answer.id, ids, |undo| {
                        undo.undo_media(&mut media)
                    });
                    changes.medias.push(MediaItem {
                        item: answer,
                        relations: media.relations,
                    });
                }
            }
            let key = self.text_key_of(library);
            let (mut changed, undos) =
                (self.queue).rebase(library, &mut changes, ids, key.as_ref());
            let current = self.current(library, &changes, &undos).await?;
            changed.extend(self.queue.accept(&current, undos));
            let generation = self.generation(library).await?;
            let written = (self.store)
                .remove_actions(library, generation, ids.to_vec(), changes)
                .await?;
            if !changed.is_empty() {
                self.store.update_actions(changed).await?;
            }
            let mut state = self.queue.lock();
            // A page read before the server deleted them never writes them again
            // (`Queue::drop_deleted`): the action that kept them out is gone.
            let deleted: Vec<String> = (state.actions.iter())
                .filter(|a| ids.contains(&a.id))
                .filter_map(|a| match &a.action {
                    Action::MediaDelete { media } => Some(media.clone()),
                    _ => None,
                })
                .collect();
            if !deleted.is_empty() {
                drop(self.viewing.begin());
                let at = self.viewing.started();
                let medias = state.deleted.entry(library.to_owned()).or_default();
                medias.extend(deleted.into_iter().map(|media| (media, at)));
            }
            state.actions.retain(|a| !ids.contains(&a.id));
            written
        };
        self.told(library, written).await
    }
}

/// What the server answered a batch: the medias changed, the book, the rating, or the
/// person.
#[derive(Default)]
struct Answers {
    medias: Vec<Media>,
    books: Vec<ItemWithRelations<Book>>,
    ratings: Vec<TitleRating>,
    people: Vec<Person>,
}

/// What to send to remove `wanted` from `stored`: the stored values that match one
/// (as the server keeps them), and those that match none as they are.
fn stored_matches<T: Clone>(
    stored: &[T],
    wanted: &[T],
    matches: impl Fn(&T, &T) -> bool,
) -> Vec<T> {
    let mut sent = Vec::new();
    for value in wanted {
        let found: Vec<&T> = stored.iter().filter(|s| matches(s, value)).collect();
        if found.is_empty() {
            sent.push(value.clone());
        }
        sent.extend(found.into_iter().cloned());
    }
    sent
}
