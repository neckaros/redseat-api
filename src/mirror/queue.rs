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
//!   older one is not done; a title's deletion changes every item linked to it, and
//!   waits for the older changes of links. A library whose passphrase is not set waits: its names are
//!   encrypted when sent. Done or gone (404): removed, the server's answer written. The
//!   server unreachable: kept, without counting. Refused (403, another 4xx): failed.
//!   Another error: counted, failed after [`MAX_ATTEMPTS`]. Actions left for later are
//!   tried again after a growing delay; failed ones at each new connection.
//! - **The sync** writes what the server sends with the waiting actions applied again
//!   ([`super::actions::rebase`]), under the same lock: it never brings back a deleted
//!   media nor undoes a change not sent yet. Once the server deleted a media or a title,
//!   a page read before still leaves it out (`Queue::drop_deleted`).

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use super::actions::{
    Action, ActionCounts, ActionStatus, MAX_ATTEMPTS, QueuedAction, RebasedUndo, Undo, rebase,
};
use super::edits::{PersonChange, TagChange};
use super::items::{Item, ItemKey, Items, Listed, of_kind, touched};
use super::store::{Changes, Removal, SyncKind, TitleRating, Written, has_value};
use super::{Inner, MAX_RETRY_DELAY, Mirror, MirrorEvent, RETRY_DELAY};
use crate::client::now_ms;
use crate::error::{Error, ErrorKind, Result};
use crate::library::{LibraryApi, MediaItem, first_version_change};
use crate::library_keys::LibraryKeys;
use crate::record::{self, RecordChange};
use crate::texts::Texts;
use crate::types::media::{Media, MediaForUpdate};
use crate::types::person::PersonForUpdate;
use crate::types::tag::TagForUpdate;
use redseat_crypto::v2::ItemType;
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
    /// The items the server deleted for this app, by library: with the changes
    /// started once it had ([`super::viewing::ViewingWrites::started`]). A page read
    /// before may still have them.
    deleted: HashMap<String, HashMap<ItemKey, u64>>,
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
    /// newer than the one kept: the sync goes past it meanwhile; so does what the
    /// deletion of a title deletes with it. Returns the deletions changed, to store, and the other actions' undo against what the server sent: to
    /// keep for the items the copy takes ([`Queue::accept`]). `keys`: the library's,
    /// when encrypted and unlocked.
    pub(super) fn rebase(
        &self,
        library: &str,
        changes: &mut Changes,
        sent: &[i64],
        keys: Option<&LibraryKeys>,
    ) -> (Vec<QueuedAction>, Vec<RebasedUndo>) {
        let mut state = self.lock();
        let waiting = state.actions.iter().filter(|a| !sent.contains(&a.id));
        let rebased = rebase(waiting, library, changes, keys);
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
        let mut held = HashSet::new();
        for (id, taken) in rebased.taken {
            let Some(action) = (state.actions.iter_mut()).find(|a| a.id == id) else {
                continue;
            };
            let mut undo = Undo::title(action.undo.as_ref()).unwrap_or_default();
            let keys = undo.hold(taken);
            if !keys.is_empty() {
                action.undo = Undo::Title(Box::new(undo)).to_json();
                changed.push(action.clone());
                held.extend(keys);
            }
        }
        drop(state);
        // What the actions before a deletion did to an item it holds now.
        let (held_undos, undos) = (rebased.undos.into_iter())
            .partition(|(_, kind, item, _)| held.contains(&(*kind, item.clone())));
        changed.extend(self.accept(&held, held_undos));
        (changed, undos)
    }

    /// Keeps the undo found by [`Queue::rebase`] of the actions whose item the server
    /// sent is `current` ([`Inner::current`]): discarding one puts back what the
    /// server last sent. Returns the actions changed, to store.
    pub(super) fn accept(
        &self,
        current: &HashSet<ItemKey>,
        undos: Vec<RebasedUndo>,
    ) -> Vec<QueuedAction> {
        let mut state = self.lock();
        let mut changed = Vec::new();
        for (id, kind, item, undo) in undos {
            let key = (kind, item);
            if !current.contains(&key) {
                continue;
            }
            if let Some(action) = state.actions.iter_mut().find(|a| a.id == id) {
                let undo = match undo {
                    // Only of this item: the deletion holds others.
                    Undo::Title(newer) => {
                        let mut held = Undo::title(action.undo.as_ref()).unwrap_or_default();
                        held.replace(&key, *newer);
                        Undo::Title(Box::new(held))
                    }
                    undo => undo,
                }
                .to_json();
                if action.undo != undo {
                    action.undo = undo;
                    changed.push(action.clone());
                }
            }
        }
        changed
    }

    /// The actions waiting in `library`, not being sent, on an item the server removed
    /// (`removals`): the copy removed it (`written`; a show's episodes too), or it is a
    /// media or a title whose deletion waits and the removal is not older than what the
    /// deletion keeps (the store's rule: an item modified after a removal came back
    /// since, and stays).
    pub(super) fn gone(&self, library: &str, removals: &[Removal], written: &Written) -> Vec<i64> {
        if removals.is_empty() {
            return Vec::new();
        }
        let state = self.lock();
        (state.actions.iter())
            .filter(|a| a.library == library && a.status != ActionStatus::Sending)
            .filter(|a| {
                let key = a.action.target();
                if (written.get(&key.0)).is_some_and(|ids| ids.removed.contains(&key.1)) {
                    return true;
                }
                let Some(removal) = removals.iter().find(|r| (r.kind, &r.id) == (key.0, &key.1))
                else {
                    return false;
                };
                let kept = match a.undo.as_ref().and_then(Undo::from_json) {
                    Some(Undo::Media { media }) => media.modified(),
                    Some(Undo::Title(undo)) => undo.gone.versions().remove(&key).unwrap_or(0),
                    _ => return false,
                };
                removal.date.is_none_or(|date| kept <= date)
            })
            .map(|a| a.id)
            .collect()
    }

    /// The actions of `library`, in order.
    #[cfg(all(feature = "app", not(target_arch = "wasm32")))]
    pub(super) fn actions_of(&self, library: &str) -> Vec<QueuedAction> {
        (self.lock().actions.iter())
            .filter(|a| a.library == library)
            .cloned()
            .collect()
    }

    /// The medias among what the server removed (`removals`), but one whose deletion
    /// waits here with a newer version: it came back since.
    pub(super) fn deleted_medias(&self, library: &str, removals: &[Removal]) -> Vec<String> {
        (removals.iter())
            .filter(|removal| removal.kind == SyncKind::Medias)
            .filter(|removal| {
                let held = || self.held::<MediaItem>(library, &removal.id);
                (removal.date).is_none_or(|date| held().is_none_or(|kept| kept.modified() <= date))
            })
            .map(|removal| removal.id.clone())
            .collect()
    }

    /// The items the server removed (`removals`) that the deletion of a title holds are
    /// not put back any more. Returns the deletions changed, to store.
    pub(super) fn forget_held(&self, library: &str, removals: &[Removal]) -> Vec<QueuedAction> {
        let mut changed = Vec::new();
        if removals.is_empty() {
            return changed;
        }
        let mut state = self.lock();
        for action in (state.actions.iter_mut())
            .filter(|a| a.library == library && a.action.deleted_title().is_some())
        {
            let Some(mut undo) = Undo::title(action.undo.as_ref()) else {
                continue;
            };
            let mut held = undo.gone.versions();
            held.extend(undo.unlinked.versions());
            let mut forgot = false;
            for removal in removals {
                let key = (removal.kind, removal.id.clone());
                if (held.get(&key))
                    .is_some_and(|kept| removal.date.is_none_or(|date| *kept <= date))
                {
                    undo.forget(&key);
                    forgot = true;
                }
            }
            if forgot {
                action.undo = Undo::Title(Box::new(undo)).to_json();
                changed.push(action.clone());
            }
        }
        changed
    }

    /// Forgets actions the store removed.
    pub(super) fn drop_actions(&self, ids: &[i64]) {
        self.lock().actions.retain(|a| !ids.contains(&a.id));
    }

    /// The item a deletion waiting in `library` keeps, to put back if discarded.
    pub(super) fn held<T: Item>(&self, library: &str, id: &str) -> Option<T> {
        let state = self.lock();
        for action in state.actions.iter().filter(|a| a.library == library) {
            if action.action.deleted_title().is_none()
                && !matches!(&action.action, Action::MediaDelete { media } if media == id)
            {
                continue;
            }
            let mut held = match action.undo.as_ref().and_then(Undo::from_json) {
                Some(Undo::Media { media }) => Changes {
                    medias: vec![*media],
                    ..Default::default()
                },
                Some(Undo::Title(undo)) => undo.gone,
                _ => continue,
            };
            let items = std::mem::take(T::list_mut(&mut held));
            if let Some(item) = items.into_iter().find(|item| item.key() == id) {
                return Some(item);
            }
        }
        None
    }

    /// The items of `kind` that the deletions of titles waiting in `library` keep, whose
    /// `field` has `value`: those [`super::MirrorStore::ids_with`] no longer finds.
    pub(super) fn held_with(
        &self,
        library: &str,
        kind: SyncKind,
        field: &str,
        value: &str,
    ) -> Vec<String> {
        let state = self.lock();
        let mut ids = Vec::new();
        for action in (state.actions.iter())
            .filter(|a| a.library == library && a.action.deleted_title().is_some())
        {
            let gone = Undo::title(action.undo.as_ref()).unwrap_or_default().gone;
            of_kind!(kind, T => ids.extend(
                (T::list(&gone).iter())
                    .filter(|item| {
                        serde_json::to_value(item).is_ok_and(|item| has_value(&item, field, value))
                    })
                    .map(Item::key)
            ));
        }
        ids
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
                && (a.action.deleted_title().is_some()
                    || a.action.target() == (kind, id.to_owned()))
        });
        for action in waiting {
            if let Some(value) = action.undo.as_ref().and_then(Undo::from_json) {
                undo(value);
            }
        }
    }

    /// The ratings of `library` that actions waiting or failed make, by key.
    pub(super) fn rated(&self, library: &str) -> Vec<String> {
        self.targets(library, |a| matches!(a, Action::TitleRating { .. }))
    }

    /// The tags of `library` that actions waiting or failed change.
    pub(super) fn updated_tags(&self, library: &str) -> Vec<String> {
        self.targets(library, |a| matches!(a, Action::TagUpdate { .. }))
    }

    fn targets(&self, library: &str, select: impl Fn(&Action) -> bool) -> Vec<String> {
        let state = self.lock();
        (state.actions.iter())
            .filter(|a| a.library == library && select(&a.action))
            .map(|a| a.action.target().1)
            .collect()
    }

    /// Whether one of these actions deletes a title.
    pub(super) fn delete_a_title(&self, ids: &[i64]) -> bool {
        let state = self.lock();
        (state.actions.iter()).any(|a| ids.contains(&a.id) && a.action.deleted_title().is_some())
    }

    /// Drops from a page read from the server since `started` the items it deleted for
    /// this app after: the page is older than the deletion.
    pub(super) fn drop_deleted(&self, library: &str, changes: &mut Changes, started: u64) {
        let state = self.lock();
        let Some(deleted) = state.deleted.get(library) else {
            return;
        };
        let kept = |key: &ItemKey| deleted.get(key).is_none_or(|at| started >= *at);
        for kind in SyncKind::ALL {
            of_kind!(kind, T => T::list_mut(changes).retain(|item| kept(&(kind, item.key()))));
        }
        (changes.episodes).retain(|episode| kept(&(SyncKind::Series, episode.serie.clone())));
    }

    /// Forgets the actions of a removed library (the store removed them with it).
    pub(super) fn forget(&self, library: &str) {
        let mut state = self.lock();
        state.actions.retain(|a| a.library != library);
        state.deleted.remove(library);
    }
}

impl QueueState {
    /// Keeps the undo of `redone`, made again; returns these actions, to store.
    fn keep_undos(&mut self, redone: Vec<QueuedAction>) -> Vec<QueuedAction> {
        let mut changed = Vec::new();
        for queued in redone {
            if let Some(action) = self.actions.iter_mut().find(|a| a.id == queued.id) {
                action.undo = queued.undo;
                changed.push(action.clone());
            }
        }
        changed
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
        // The library is to unlock, or to confirm by an admin.
        | Error::PassphraseRequired
        | Error::KeyringNotConfirmed
        | Error::Transport { status: None, .. } => Failure::Offline,
        Error::Forbidden { .. }
        | Error::Duplicate { .. }
        | Error::Transport {
            status: Some(_), ..
        } => Failure::Refused,
        _ => Failure::Retry,
    }
}

impl Mirror {
    /// Queues changes of the user's in `library`, in order: the copy changes at once
    /// (told as any change), and the server gets them when it can be reached, now if
    /// connected. A newer value of a field replaces one not sent yet
    /// ([`Action::replaces`]); a deletion drops what waits for its media or its title
    /// (and for the medias deleted with it). A tag put under one of its own descendants
    /// is refused, and nothing is queued. Works offline; the actions stay across
    /// restarts.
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
    /// deleted media or title comes back, a tag added goes away, a rating or a name is
    /// the one before.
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
            let mut older: Vec<QueuedAction> = (self.queue.lock().actions.iter())
                .filter(|old| old.library == library)
                .cloned()
                .collect();
            let mut items = Items::read(self, library, &actions, &older, &HashSet::new()).await?;
            let mut replaced: Vec<i64> = Vec::new();
            // The actions kept made again without those replaced.
            let mut redone: HashSet<i64> = HashSet::new();
            // Those of this call are replaced and made again like the ones queued before
            // them: in `older` too, by an id below 0 until the store gives theirs.
            for (new, action) in (1..).zip(actions) {
                items.check(&action)?;
                // Those it replaces are undone first: discarding it gives what was
                // before them.
                let dropped: HashSet<i64> = (older.iter())
                    .filter(|old| old.status != ActionStatus::Sending)
                    .filter(|old| items.drops(&action, &old.action))
                    .map(|old| old.id)
                    .collect();
                if !dropped.is_empty() {
                    redone.extend(items.redo(&mut older, &dropped));
                    older.retain(|old| !dropped.contains(&old.id));
                    replaced.extend(dropped.into_iter().filter(|id| *id > 0));
                }
                let undo = items.apply(&action, now);
                older.push(QueuedAction {
                    id: -new,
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
            let (queued, mut older): (Vec<_>, Vec<_>) = older.into_iter().partition(|a| a.id < 0);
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
            older.retain(|old| redone.contains(&old.id));
            let redone = {
                let mut state = self.queue.lock();
                state.actions.retain(|a| !replaced.contains(&a.id));
                let redone = state.keep_undos(older);
                for (mut action, id) in queued.into_iter().zip(ids) {
                    action.id = id;
                    state.actions.push(action);
                }
                redone
            };
            if !redone.is_empty() {
                self.store.update_actions(redone).await?;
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
                let ids: HashSet<i64> = (chosen.iter())
                    .filter(|a| a.library == library)
                    .map(|a| a.id)
                    .collect();
                let mut queued: Vec<QueuedAction> = (self.queue.lock().actions.iter())
                    .filter(|a| a.library == library)
                    .cloned()
                    .collect();
                let mut items = Items::read(self, &library, &[], &queued, &ids).await?;
                let redone = items.redo(&mut queued, &ids);
                queued.retain(|a| redone.contains(&a.id));
                let ids: Vec<i64> = ids.into_iter().collect();
                let generation = self.generation(&library).await?;
                let written = (self.store)
                    .remove_actions(&library, generation, ids.clone(), items.into_changes())
                    .await?;
                let redone = {
                    let mut state = self.queue.lock();
                    state.actions.retain(|a| !ids.contains(&a.id));
                    state.keep_undos(queued)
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

    /// The library's connection when its actions can be sent: connected, and its keys
    /// there to write with if it is encrypted (names are encrypted when sent).
    fn ready_api(&self, library: &str) -> Option<LibraryApi> {
        let state = self.lock();
        let api = state.connection.as_ref()?.apis.get(library)?.clone();
        let crypt = state.libraries.iter().find(|l| l.id == library)?.crypt == Some(true);
        let writes = || (api.keys().get()).is_ok_and(|keys| keys.writing_key().is_ok());
        (!crypt || writes()).then_some(api)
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
            // The libraries with an older change of links: the deletion of a title waits
            // for it, so the server deletes the medias the copy showed as the title's.
            let mut links = HashSet::new();
            (state.actions.iter())
                .filter(|a| {
                    let library = a.library.as_str();
                    let mut oldest = a.action.deleted_title().is_none() || !links.contains(library);
                    for item in touched(a) {
                        oldest &= items.insert((library, item));
                    }
                    if a.action.changes_links() {
                        links.insert(library);
                    }
                    oldest
                })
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
        // Each goes in the record of its media, in a request of its own: one that fails
        // is not to hold the others.
        let alone =
            (lead.action.media_update()).is_some_and(|update| self.goes_in_records(&api, &update));
        let mut batch = vec![lead.clone()];
        if delete || (update.is_some() && !alone) {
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
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(Changes::default()),
            result => result,
        };
        let step = match result {
            Ok(answer) => match self.sent(&library, &ids, answer).await {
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

    /// Sends a batch ([`Self::next_batch`]): the items the server answers it changed,
    /// written before the action goes, so a sync page read before cannot undo it.
    async fn send(&self, api: &LibraryApi, batch: &[QueuedAction]) -> Result<Changes> {
        let action = &batch[0].action;
        let unknown = || Error::transport(format!("cannot send a {} action", action.name()));
        let medias = || -> Vec<String> { batch.iter().map(|a| a.action.target().1).collect() };
        match action {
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
            Action::TitleRating { kind, id, rating } => {
                let rating = api.set_rating(kind, id, f64::from(*rating)).await?;
                return Ok(Changes {
                    ratings: TitleRating::from_server(rating).into_iter().collect(),
                    ..Default::default()
                });
            }
            // The server's answer has the book's relations, but its event that follows
            // has none: the copy keeps its own (`keep`).
            Action::BookAddTags { book, .. }
            | Action::BookRemoveTags { book, .. }
            | Action::BookAddPeople { book, .. }
            | Action::BookRemovePeople { book, .. }
            | Action::BookSerie { book, .. }
            | Action::BookUpdate { book, .. } => {
                let mut update = action.book_update().ok_or_else(unknown)?;
                if let Some(name) = update.name.take() {
                    update.name = Some(self.text_to_send(api, ItemType::Book, name)?);
                }
                if let Some(overview) = update.overview.take() {
                    update.overview = Some(self.text_to_send(api, ItemType::Book, overview)?);
                }
                return Ok(Changes {
                    books: vec![api.update_book(book, &update).await?],
                    ..Default::default()
                });
            }
            Action::MovieUpdate { movie, .. }
            | Action::MovieAddTags { movie, .. }
            | Action::MovieRemoveTags { movie, .. }
            | Action::MovieAddSeries { movie, .. }
            | Action::MovieRemoveSeries { movie, .. } => {
                let mut update = action.movie_update().ok_or_else(unknown)?;
                if let Some(name) = update.name.take() {
                    update.name = Some(self.text_to_send(api, ItemType::Movie, name)?);
                }
                return Ok(Changes::movie(api.update_movie(movie, &update).await?));
            }
            Action::SerieUpdate { serie, .. }
            | Action::SerieAddTags { serie, .. }
            | Action::SerieRemoveTags { serie, .. } => {
                let mut update = action.serie_update().ok_or_else(unknown)?;
                if let Some(name) = update.name.take() {
                    update.name = Some(self.text_to_send(api, ItemType::Serie, name)?);
                }
                if let Some(alt) = update.alt.take() {
                    let alt =
                        (alt.into_iter()).map(|alt| self.text_to_send(api, ItemType::Serie, alt));
                    update.alt = Some(alt.collect::<Result<_>>()?);
                }
                return Ok(Changes {
                    series: vec![api.update_serie(serie, &update).await?],
                    ..Default::default()
                });
            }
            Action::TagUpdate { tag, data } => {
                let update = self.tag_to_send(api, tag, data).await?;
                return Ok(Changes {
                    tags: vec![api.update_tag(tag, &update).await?],
                    ..Default::default()
                });
            }
            Action::MovieDelete {
                movie,
                delete_medias,
            } => {
                api.remove_movie(movie, *delete_medias).await?;
            }
            Action::SerieDelete {
                serie,
                delete_medias,
            } => {
                api.remove_serie(serie, *delete_medias).await?;
            }
            Action::BookDelete {
                book,
                delete_medias,
            } => {
                api.remove_book(book, *delete_medias).await?;
            }
            // The server answers nothing of the channel: read once it has the tags (sent
            // again after a failure, a tag there is not added twice).
            Action::ChannelAddTags { channel, tags } => {
                for tag in tags {
                    api.add_tag_to_channel(channel, tag).await?;
                }
                return Ok(Changes {
                    channels: vec![api.get_channel(channel).await?],
                    ..Default::default()
                });
            }
            Action::ChannelRemoveTags { channel, tags } => {
                for tag in tags {
                    api.remove_tag_from_channel(channel, tag).await?;
                }
                return Ok(Changes {
                    channels: vec![api.get_channel(channel).await?],
                    ..Default::default()
                });
            }
            Action::PersonUpdate { person, data } => {
                let update = self.person_to_send(api, person, data).await?;
                return Ok(Changes {
                    people: vec![api.update_person(person, &update).await?],
                    ..Default::default()
                });
            }
            action => {
                let update = action.media_update().ok_or_else(unknown)?;
                let medias = self.update_medias(api, &medias(), &update).await?;
                return Ok(Changes {
                    medias: (medias.into_iter())
                        .map(|item| MediaItem {
                            item,
                            relations: None,
                        })
                        .collect(),
                    ..Default::default()
                });
            }
        }
        Ok(Changes::default())
    }

    /// Whether a change of medias goes in their records.
    fn goes_in_records(&self, api: &LibraryApi, update: &MediaForUpdate) -> bool {
        let keyring = || self.keys_of(api.id()).is_some_and(|k| k.ring().is_some());
        api.is_encrypted()
            && keyring()
            && RecordChange::new(update.clone()).is_ok_and(|change| change.changes_record())
    }

    /// The same change of several medias: in one request, but for what an encrypted
    /// library with a keyring keeps in the record of each ([`LibraryApi::change_media`]). One of those no
    /// longer on the server is left out.
    async fn update_medias(
        &self,
        api: &LibraryApi,
        medias: &[String],
        update: &MediaForUpdate,
    ) -> Result<Vec<Media>> {
        if !api.is_encrypted() || !RecordChange::new(update.clone())?.changes_record() {
            return api.update_medias(medias, update).await;
        }
        let keys = self.held_keys(api.id())?;
        if keys.ring().is_none() {
            let update = first_version_change(&keys, update)?;
            return api.update_medias(medias, &update).await;
        }
        let mut changed = Vec::with_capacity(medias.len());
        for media in medias {
            match api.change_media(media, update).await {
                Ok(media) => changed.push(media),
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        Ok(changed)
    }

    /// A text of an item (`of`) as the server keeps it: encrypted in an encrypted library.
    fn text_to_send(&self, api: &LibraryApi, of: ItemType, text: String) -> Result<String> {
        match api.is_encrypted() {
            true => self.held_keys(api.id())?.write_text(of, &text),
            false => Ok(text),
        }
    }

    fn held_keys(&self, library: &str) -> Result<Arc<LibraryKeys>> {
        self.keys_of(library).ok_or(Error::PassphraseRequired)
    }

    /// A person's update as the server takes it. In an encrypted library the server
    /// cannot tell an encrypted name or link from another: the person is read from
    /// the server, the change made on it by text (in the server's order: replaced,
    /// added, removed) and the other names and links sent as whole lists, what it adds
    /// encrypted (a pasted URL read first, `parse_url`). Sent again after an answer
    /// lost, it finds them there and adds nothing twice.
    async fn person_to_send(
        &self,
        api: &LibraryApi,
        id: &str,
        change: &PersonChange,
    ) -> Result<PersonForUpdate> {
        let mut update = change.update();
        if !api.is_encrypted() {
            return Ok(update);
        }
        let keys = self.held_keys(api.id())?;
        let encrypt = |text: &str| keys.write_text(ItemType::Person, text);
        if let Some(name) = update.name.take() {
            update.name = Some(encrypt(&name)?);
        }
        let alts =
            change.alt.is_some() || change.add_alts.is_some() || change.remove_alts.is_some();
        let socials = change.add_socials.is_some()
            || change.remove_socials.is_some()
            || change.add_social_url.is_some();
        update.add_alts = None;
        update.remove_alts = None;
        update.add_socials = None;
        update.remove_socials = None;
        update.add_social_url = None;
        if !alts && !socials {
            return Ok(update);
        }
        let mut person = api.get_person(id).await?.ok_or_else(|| Error::NotFound {
            message: format!("no person {id} on the server"),
            path: None,
        })?;
        let mut change = change.clone();
        if let Some(url) = change.add_social_url.take() {
            let link = api.parse_url(&url).await?;
            change.add_socials.get_or_insert_with(Vec::new).push(link);
        }
        let added = change.apply(&mut person, Some(&keys));
        if alts {
            let replaced = change.alt.is_some();
            let alt = (person.alt.unwrap_or_default().into_iter())
                .map(|alt| match replaced || added.added_alts.contains(&alt) {
                    true => encrypt(&alt),
                    false => Ok(alt),
                })
                .collect::<Result<_>>()?;
            update.alt = Some(alt);
        }
        if socials {
            let links = (person.socials.unwrap_or_default().into_iter())
                .map(|link| match added.added_socials.contains(&link) {
                    true => Ok(RsLink {
                        platform: encrypt(&link.platform)?,
                        id: encrypt(&link.id)?,
                        ..link
                    }),
                    false => Ok(link),
                })
                .collect::<Result<_>>()?;
            update.socials = Some(links);
        }
        Ok(update)
    }

    /// A tag's update as the server takes it: in an encrypted library, its names go
    /// encrypted, and its other names as a whole list, like a person's
    /// ([`Self::person_to_send`]).
    async fn tag_to_send(
        &self,
        api: &LibraryApi,
        id: &str,
        change: &TagChange,
    ) -> Result<TagForUpdate> {
        let mut update = change.update();
        if !api.is_encrypted() {
            return Ok(update);
        }
        if let Some(name) = update.name.take() {
            update.name = Some(self.text_to_send(api, ItemType::Tag, name)?);
        }
        if update.add_alts.take().is_none() & update.remove_alts.take().is_none() {
            return Ok(update);
        }
        let keys = self.held_keys(api.id())?;
        let mut tag = api.get_tag(id).await?.ok_or_else(|| Error::NotFound {
            message: format!("no tag {id} on the server"),
            path: None,
        })?;
        let added = change.apply(&mut tag, Some(&keys)).added_alts;
        let alt = (tag.alt.unwrap_or_default().into_iter())
            .map(|alt| match added.contains(&alt) {
                true => self.text_to_send(api, ItemType::Tag, alt),
                false => Ok(alt),
            })
            .collect::<Result<_>>()?;
        update.alt = Some(alt);
        Ok(update)
    }

    /// Takes out of what the server sent of a library with a keyring what should be
    /// encrypted and is not ([`Texts::clean`]): then a text in clear in the copy is one the
    /// user typed, and waits to be sent.
    pub(super) fn clean(&self, library: &str, changes: &mut Changes) {
        match self.keyring_kept(library) {
            Some(kept) => changes.clean(kept.first_version),
            // Only a library with a keyring has records, whatever the server says of it.
            None => (changes.medias.iter_mut()).for_each(|media| record::clean(&mut media.item)),
        }
    }

    /// Removes actions the server has, and writes the items it answered to the copy: the
    /// user's own values (watched, progress, a media's rating) as the copy has them, its
    /// relations too when the answer has none, with the actions still waiting applied.
    /// Their newer date keeps an older page of a sync from undoing the change. A title
    /// deleted: the library syncs again, for what the server took out of it.
    async fn sent(&self, library: &str, ids: &[i64], answer: Changes) -> Result<()> {
        let titles = self.queue.delete_a_title(ids);
        let written = {
            let _write = self.viewing.write.lock().await;
            let mut changes = answer;
            self.clean(library, &mut changes);
            let all = changes.keys();
            // A media whose deletion was queued meanwhile is not in the copy: the
            // deletion's stands in, and `rebase` makes the answer what discarding the
            // deletion puts back. One in neither is left to the sync: its answer has no
            // relations.
            let missing = self.keep(library, &mut changes, ids, true, &all).await?;
            (changes.medias).retain(|m| !missing.contains(&(SyncKind::Medias, m.key())));
            let renamed: Vec<String> = changes.tags.iter().map(|tag| tag.id.clone()).collect();
            let keys = self.keys_of(library);
            let (mut changed, undos) =
                (self.queue).rebase(library, &mut changes, ids, keys.as_deref());
            let generation = self.generation(library).await?;
            self.repath(library, generation, &mut changes, renamed)
                .await?;
            let current = self.current(library, generation, &changes, &undos).await?;
            changed.extend(self.queue.accept(&current, undos));
            let written = (self.store)
                .remove_actions(library, generation, ids.to_vec(), changes)
                .await?;
            if !changed.is_empty() {
                self.store.update_actions(changed).await?;
            }
            let mut state = self.queue.lock();
            // A page read before the server deleted them never writes them again
            // (`Queue::drop_deleted`): the action that kept them out is gone.
            let mut deleted: Vec<ItemKey> = Vec::new();
            for action in state.actions.iter().filter(|a| ids.contains(&a.id)) {
                if action.action.deleted_title().is_some() {
                    deleted.push(action.action.target());
                    let undo = Undo::title(action.undo.as_ref()).unwrap_or_default();
                    deleted.extend(undo.gone.keys());
                } else if matches!(action.action, Action::MediaDelete { .. }) {
                    deleted.push(action.action.target());
                }
            }
            if !deleted.is_empty() {
                drop(self.viewing.begin());
                let at = self.viewing.started();
                let items = state.deleted.entry(library.to_owned()).or_default();
                items.extend(deleted.into_iter().map(|item| (item, at)));
            }
            state.actions.retain(|a| !ids.contains(&a.id));
            written
        };
        self.told(library, written).await?;
        if titles {
            self.enqueue(library, false);
        }
        Ok(())
    }
}
