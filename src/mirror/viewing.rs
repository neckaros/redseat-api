//! What the user watched and where they stopped: the per-user fields of movies and
//! episodes (`watched`, `progress`, `progress_modified`), a book's `watched`, and a
//! media's `progress` and `rating`.
//!
//! The server keeps them per user, and changing them does not change an item's
//! `modified`: a sync from a watermark never brings them again. What this app changes is
//! written to the copy at once; what another device did comes by events and, after
//! being offline, is read again once per connection (`elsewhere.rs`,
//! [`Mirror::refresh_viewing`]).

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, PoisonError};

use serde::de::DeserializeOwned;

use super::actions::{Action, RebasedUndo};
use super::items::{Item, ItemKey, Listed, of_kind, repath};
use super::store::{Changes, FileLinks, SyncKind, Written};
use super::sync::{PAGE_OVERLAP, fetch_page};
use super::{Inner, Mirror, MirrorEvent, PAGE_SIZE, not_connected};
use crate::client::now_ms;
use crate::error::{Error, Result};
use crate::library::LibraryApi;
use crate::types::episode::Episode;
use crate::types::library::LibraryType;

/// Pages read at most by [`Mirror::refresh_viewing`]: a server that ignores `offset`
/// would otherwise be read forever.
const MAX_PAGES: usize = 1000;
/// Reads of one page by [`Mirror::refresh_viewing`] while the user's own changes keep
/// coming: past them the page is left as it is, for the next refresh.
const MAX_PAGE_READS: usize = 3;

/// The user's own watched and progress changes, in any library: rare enough to count
/// together. A page read from the server before one of them reached it may hold the
/// old value. So what is written from a page read since `started` checks, under
/// `write` (which the changes' own writes to the copy take too), that no change
/// started since nor is under way: else a refresh reads the page again, and a sync or
/// an event keeps the stored ones ([`Inner::write_fetched`]). A deletion of medias or
/// titles the server did counts as a change started too: a page read before it leaves
/// them out (`Queue::drop_deleted`).
#[derive(Default)]
pub(super) struct ViewingWrites {
    /// Changes under way, and changes started so far.
    counts: Mutex<(usize, u64)>,
    pub(super) write: tokio::sync::Mutex<()>,
}

impl ViewingWrites {
    fn counts(&self) -> std::sync::MutexGuard<'_, (usize, u64)> {
        self.counts.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Changes under way, and started so far.
    fn seen(&self) -> (usize, u64) {
        *self.counts()
    }

    /// The changes started so far: noted before a page is read.
    pub(super) fn started(&self) -> u64 {
        self.seen().1
    }

    /// No change started since `started`, nor is under way.
    pub(super) fn quiet_since(&self, started: u64) -> bool {
        self.seen() == (0, started)
    }

    /// A change starts; it ends when the guard drops, done or failed.
    pub(super) fn begin(&self) -> Pending<'_> {
        let mut counts = self.counts();
        counts.0 += 1;
        counts.1 += 1;
        Pending { writes: self }
    }
}

/// A change of the user's under way.
pub(super) struct Pending<'a> {
    writes: &'a ViewingWrites,
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        let mut counts = self.writes.counts();
        counts.0 = counts.0.saturating_sub(1);
    }
}

impl Inner {
    /// Writes a page of a sync or an event read from the server since `started`
    /// ([`ViewingWrites::started`]); the items `relations_kept` keep the copy's relations
    /// (sent without them). If a change of the user's started since, or is under way,
    /// they keep the stored watched, progress and rating: the page may be older than the
    /// change.
    pub(super) async fn write_fetched(
        &self,
        library: &str,
        generation: i64,
        mut changes: Changes,
        started: u64,
        relations_kept: HashSet<ItemKey>,
    ) -> Result<()> {
        let _write = self.viewing.write.lock().await;
        let viewing = !self.viewing.quiet_since(started);
        if viewing || !relations_kept.is_empty() {
            (self.keep(library, &mut changes, &[], viewing, &relations_kept)).await?;
        }
        // Nor does it undo a change of the user's not sent yet, or bring back an item
        // deleted since.
        self.queue.drop_deleted(library, &mut changes, started);
        self.write_rebased(library, generation, changes).await
    }

    /// Writes what the server sent with the actions waiting applied again
    /// ([`super::queue::Queue::rebase`]), and keeps their undo against it where the
    /// copy took it. Under the copy's write lock.
    pub(super) async fn write_rebased(
        &self,
        library: &str,
        generation: i64,
        mut changes: Changes,
    ) -> Result<()> {
        self.clean(library, &mut changes);
        let keys = self.keys_of(library);
        let (mut changed, undos) = (self.queue).rebase(library, &mut changes, &[], keys.as_deref());
        self.repath(library, generation, &mut changes, Vec::new())
            .await?;
        let current = self.current(library, generation, &changes, &undos).await?;
        changed.extend(self.queue.accept(&current, undos));
        let removals = changes.removed.clone();
        let mut written = Written::default();
        if !changes.is_empty() {
            written = self.store.apply(library, generation, changes).await?;
        }
        self.photos_deleted(library, self.queue.deleted_medias(library, &removals))
            .await?;
        // An item the server removed: the actions waiting on it are moot, dropped
        // (discarding a deletion would bring back what is gone).
        changed.extend(self.queue.forget_held(library, &removals));
        let gone = self.queue.gone(library, &removals, &written);
        // A title gone: what the server left of what was linked to it is read again.
        let titles = self.queue.delete_a_title(&gone);
        if !gone.is_empty() {
            (self.store)
                .remove_actions(library, generation, gone.clone(), Changes::default())
                .await?;
            self.queue.drop_actions(&gone);
            changed.retain(|a| !gone.contains(&a.id));
        }
        if !changed.is_empty() {
            self.store.update_actions(changed).await?;
        }
        self.told(library, written).await?;
        if !gone.is_empty() {
            self.emit(MirrorEvent::Actions {
                library: library.to_owned(),
            });
        }
        if titles {
            self.enqueue(library, false);
        }
        Ok(())
    }

    /// While updates of tags wait (or for the tags `renamed` by an answer), the paths of
    /// the tags the server sent and of the copy's follow them, as in the copy when they
    /// were queued ([`repath`]).
    pub(super) async fn repath(
        &self,
        library: &str,
        generation: i64,
        changes: &mut Changes,
        mut renamed: Vec<String>,
    ) -> Result<()> {
        if changes.tags.is_empty() {
            return Ok(());
        }
        renamed.extend(self.queue.updated_tags(library));
        if renamed.is_empty() {
            return Ok(());
        }
        let mut tags = self.stored_tags(library).await?;
        let sent = changes.tags.iter().map(|tag| tag.id.clone()).collect();
        let older = (self.store)
            .stamped_before(library, SyncKind::Tags, sent, generation)
            .await?;
        for tag in &changes.tags {
            let taken = (tags.get(&tag.id))
                .is_none_or(|stored| tag.modified >= stored.modified || older.contains(&tag.id));
            if taken {
                tags.insert(tag.id.clone(), tag.clone());
            }
        }
        let mut moved: HashSet<String> = HashSet::new();
        for tag in renamed {
            moved.extend(repath(&mut tags, &tag));
        }
        for tag in &mut changes.tags {
            if let Some(whole) = tags.get(&tag.id)
                && whole.modified == tag.modified
            {
                tag.path = whole.path.clone();
                moved.remove(&tag.id);
            }
        }
        changes.moved_tags = moved.iter().filter_map(|id| tags.remove(id)).collect();
        Ok(())
    }

    /// The items of `undos` that `changes`, written with `generation`, has not older than
    /// the copy's (or the copy lacks, or read before that generation): what the server
    /// sent for them is its current value, even when the copy keeps its own item because
    /// it is the same once the actions are made again.
    pub(super) async fn current(
        &self,
        library: &str,
        generation: i64,
        changes: &Changes,
        undos: &[RebasedUndo],
    ) -> Result<HashSet<ItemKey>> {
        let sent = changes.versions();
        let mut wanted: HashMap<SyncKind, Vec<String>> = HashMap::new();
        for (_, kind, item, _) in undos {
            if sent.contains_key(&(*kind, item.clone())) {
                wanted.entry(*kind).or_default().push(item.clone());
            }
        }
        let mut stored: HashMap<ItemKey, i64> = HashMap::new();
        for (kind, ids) in wanted {
            let older = (self.store)
                .stamped_before(library, kind, ids.clone(), generation)
                .await?;
            of_kind!(kind, T => for item in self.stored::<T>(library, kind, ids).await? {
                if !older.contains(&item.key()) {
                    stored.insert((kind, item.key()), item.modified());
                }
            });
        }
        Ok((sent.into_iter())
            .filter(|(key, modified)| stored.get(key).is_none_or(|kept| modified >= kept))
            .map(|(key, _)| key)
            .collect())
    }

    /// Completes what the server sent with the copy's values, without what the actions
    /// waiting (but `sent`) did: `rebase` makes it again. With `viewing`, the user's own
    /// (watched, progress, a media's rating); for those of the items `relations` sent
    /// without them, their relations. An item whose deletion waits: the deletion's
    /// stands in. Returns the items in neither. Under the copy's write lock, so the copy
    /// and the queue agree.
    pub(super) async fn keep(
        &self,
        library: &str,
        changes: &mut Changes,
        sent: &[i64],
        viewing: bool,
        relations: &HashSet<ItemKey>,
    ) -> Result<HashSet<ItemKey>> {
        let mut missing = HashSet::new();
        for kind in [
            SyncKind::Medias,
            SyncKind::Movies,
            SyncKind::Series,
            SyncKind::Episodes,
            SyncKind::Books,
        ] {
            of_kind!(kind, T => {
                let ids: Vec<String> = T::list(changes).iter().map(Item::key).collect();
                let mut stored = self.stored_map::<T>(library, ids).await?;
                for item in T::list_mut(changes) {
                    let id = item.key();
                    let kept = stored.remove(&id).or_else(|| self.queue.held(library, &id));
                    let Some(mut kept) = kept else {
                        missing.insert((kind, id));
                        continue;
                    };
                    if viewing {
                        item.keep_viewing(&kept);
                    }
                    let mut from_copy = false;
                    if let (Some(to), Some(from)) = (item.relations(), kept.relations())
                        && to.is_none()
                        && relations.contains(&(kind, id.clone()))
                    {
                        *to = from.take();
                        from_copy = true;
                    }
                    self.queue.undo_waiting(library, kind, &id, sent, |undo| {
                        if (viewing && undo.is_viewing())
                            || (from_copy && undo.is_relations(kind))
                        {
                            item.undo(undo);
                        }
                    });
                }
            });
        }
        Ok(missing)
    }

    pub(super) async fn stored<T: DeserializeOwned>(
        &self,
        library: &str,
        kind: SyncKind,
        ids: Vec<String>,
    ) -> Result<Vec<T>> {
        self.parsed(kind, self.store.items_by_id(library, kind, ids).await?)
    }

    /// Items of `kind` as the store gives them.
    pub(super) fn parsed<T: DeserializeOwned>(
        &self,
        kind: SyncKind,
        values: Vec<serde_json::Value>,
    ) -> Result<Vec<T>> {
        (values.into_iter())
            .map(|value| {
                serde_json::from_value(value).map_err(|e| {
                    Error::storage(format!("local copy: unreadable {}: {e}", kind.name()))
                })
            })
            .collect()
    }
}

impl Mirror {
    /// What the medias of a library are the files of: which movies and episodes can
    /// be played.
    pub async fn file_links(&self, library: &str) -> Result<FileLinks> {
        self.inner.store.file_links(library).await
    }

    /// Reads the movies of a movies library, the episodes of a shows library or the
    /// books of a books library again from the server, and writes those whose per-user fields changed (watched on
    /// another device, a new resume position): they come as a change of the library,
    /// like a sync's. Nothing for other libraries. Needs the server. Never writes over
    /// a change of the user's made meanwhile (see [`ViewingWrites`]). Each connection
    /// already does it once per library, after its catch-up (see [`Mirror::connect`]).
    pub async fn refresh_viewing(&self, library: &str) -> Result<()> {
        let Some(kind) = (self.inner.library(library)).and_then(|l| viewing_kind(&l.kind)) else {
            return Ok(());
        };
        let api = self.inner.api(library).ok_or_else(not_connected)?;
        self.inner.refresh_viewing(&api, kind).await
    }

    /// Marks a movie watched now, or not watched: in the copy at once, on the server
    /// when it can be reached ([`Mirror::queue`]).
    pub async fn set_movie_watched(&self, library: &str, movie: &str, watched: bool) -> Result<()> {
        let action = Action::MovieWatched {
            movie: movie.to_owned(),
            date: watched.then(now_ms),
        };
        self.queue(library, vec![action]).await
    }

    /// Marks a book read now, or not read: in the copy at once, on the server when it
    /// can be reached ([`Mirror::queue`]).
    pub async fn set_book_watched(&self, library: &str, book: &str, read: bool) -> Result<()> {
        let action = Action::BookWatched {
            book: book.to_owned(),
            date: read.then(now_ms),
        };
        self.queue(library, vec![action]).await
    }

    /// Saves where the user stopped in a movie (milliseconds): in the copy at once, on
    /// the server when it can be reached.
    pub async fn set_movie_progress(
        &self,
        library: &str,
        movie: &str,
        progress: u64,
    ) -> Result<()> {
        let action = Action::MovieProgress {
            movie: movie.to_owned(),
            progress,
        };
        self.queue(library, vec![action]).await
    }

    /// Marks an episode watched now, or not watched: in the copy at once, on the
    /// server when it can be reached.
    pub async fn set_episode_watched(
        &self,
        library: &str,
        episode: &Episode,
        watched: bool,
    ) -> Result<()> {
        let action = Action::EpisodeWatched {
            serie: episode.serie.clone(),
            season: episode.season,
            number: episode.number,
            date: watched.then(now_ms),
        };
        self.queue(library, vec![action]).await
    }

    /// Saves where the user stopped in an episode (milliseconds): in the copy at once,
    /// on the server when it can be reached.
    pub async fn set_episode_progress(
        &self,
        library: &str,
        episode: &Episode,
        progress: u64,
    ) -> Result<()> {
        let action = Action::EpisodeProgress {
            serie: episode.serie.clone(),
            season: episode.season,
            number: episode.number,
            progress,
        };
        self.queue(library, vec![action]).await
    }
}

/// The kind holding what the user watched in a library of `kind`: the movies of a
/// movies library, the episodes of a shows library, the books of a books library.
pub(super) fn viewing_kind(kind: &LibraryType) -> Option<SyncKind> {
    match kind {
        LibraryType::Movies => Some(SyncKind::Movies),
        LibraryType::Shows => Some(SyncKind::Episodes),
        LibraryType::Books => Some(SyncKind::Books),
        _ => None,
    }
}

impl Inner {
    /// [`Mirror::refresh_viewing`] of `api`'s library, whose `kind` holds what the user
    /// watched ([`viewing_kind`]).
    pub(super) async fn refresh_viewing(&self, api: &LibraryApi, kind: SyncKind) -> Result<()> {
        let library = api.id();
        let generation = self.generation(library).await?;
        let mut offset: u32 = 0;
        let mut first: Option<String> = None;
        let viewing = &self.viewing;
        for _ in 0..MAX_PAGES {
            let mut reads = 0;
            let (page, written) = loop {
                let started = viewing.started();
                let page = fetch_page(api, kind, None, offset).await?;
                let write = viewing.write.lock().await;
                reads += 1;
                if viewing.quiet_since(started) {
                    break (page, Some(write));
                }
                // A change of the user's came meanwhile: this page may be older.
                if reads >= MAX_PAGE_READS {
                    break (page, None);
                }
            };
            // A server that ignores `offset` sends the first page again.
            if offset > 0 && page.ids.first() == first.as_ref() {
                break;
            }
            first = first.or_else(|| page.ids.first().cloned());
            let len = page.len;
            if written.is_some() {
                // Only what differs is written and told: the same item is left alone.
                // A change of the user's not sent yet stays.
                (self.write_rebased(library, generation, page.changes)).await?;
            }
            drop(written);
            if len < PAGE_SIZE as usize {
                break;
            }
            offset += len as u32 - PAGE_OVERLAP;
        }
        Ok(())
    }

    /// The generation the library's rows are stamped with: a full sync running now
    /// keeps what is written with it.
    pub(super) async fn generation(&self, library: &str) -> Result<i64> {
        let state = self.store.sync_state(library).await?;
        Ok(state.map_or(0, |state| state.generation))
    }
}
