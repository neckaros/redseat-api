//! What the user watched and where they stopped: the per-user fields of movies and
//! episodes (`watched`, `progress`, `progress_modified`), and a media's `progress`.
//!
//! The server keeps them per user, and changing them does not change an item's
//! `modified`: a sync from a watermark never brings them again. So a screen that shows
//! them reads them again from the server when it opens ([`Mirror::refresh_viewing`]),
//! and what this app changes is written to the copy at once.

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, PoisonError};

use serde::de::DeserializeOwned;

use super::actions::{Action, RebasedUndo, Undo};
use super::store::{Changes, FileLinks, SyncKind, Written};
use super::sync::{PAGE_OVERLAP, fetch_page};
use super::{Inner, Mirror, MirrorEvent, PAGE_SIZE, not_connected};
use crate::client::now_ms;
use crate::error::{Error, Result};
use crate::library::{LibraryApi, MediaItem};
use crate::types::ItemWithRelations;
use crate::types::book::Book;
use crate::types::episode::Episode;
use crate::types::library::LibraryType;
use crate::types::media::Media;
use crate::types::movie::Movie;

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
/// an event keeps the stored watched and progress, a media's progress too
/// ([`Inner::write_fetched`]). A
/// deletion of medias the server did counts as a change started too: a page read
/// before it leaves them out (`Queue::drop_deleted`).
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
    fn quiet_since(&self, started: u64) -> bool {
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
    /// ([`ViewingWrites::started`]); the medias and books `relations_kept` keep the
    /// copy's relations (sent without them). If a change of the user's started since, or is
    /// under way, its movies and episodes keep the stored watched and progress (its books the stored
    /// watched): the
    /// page may be older than the change.
    pub(super) async fn write_fetched(
        &self,
        library: &str,
        generation: i64,
        mut changes: Changes,
        started: u64,
        relations_kept: Vec<(SyncKind, String)>,
    ) -> Result<()> {
        let _write = self.viewing.write.lock().await;
        if !relations_kept.is_empty() {
            self.keep_relations(library, &mut changes, relations_kept)
                .await?;
        }
        if !self.viewing.quiet_since(started) {
            self.keep_viewing(library, &mut changes).await?;
        }
        // Nor does it undo a change of the user's not sent yet, or bring back a media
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
        let key = self.text_key_of(library);
        let (mut changed, undos) = (self.queue).rebase(library, &mut changes, &[], key.as_ref());
        let current = self.current(library, &changes, &undos).await?;
        changed.extend(self.queue.accept(&current, undos));
        let removals = changes.removed.clone();
        let mut written = Written::default();
        if !changes.is_empty() {
            written = self.store.apply(library, generation, changes).await?;
        }
        // An item the server removed: the actions waiting on it are moot, dropped
        // (discarding a deletion would bring back what is gone).
        let gone = self.queue.gone(library, &removals, &written);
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
        Ok(())
    }

    /// The items of `undos` that `changes` has not older than the copy's (or the copy
    /// lacks): what the server sent for them is its current value, even when the copy
    /// keeps its own item because it is the same once the actions are made again.
    pub(super) async fn current(
        &self,
        library: &str,
        changes: &Changes,
        undos: &[RebasedUndo],
    ) -> Result<HashSet<(SyncKind, String)>> {
        let mut sent: HashMap<(SyncKind, String), i64> = HashMap::new();
        for media in &changes.medias {
            sent.insert(
                (SyncKind::Medias, media.item.id.clone()),
                media.item.modified.unwrap_or(0),
            );
        }
        for movie in &changes.movies {
            let modified = i64::try_from(movie.item.modified).unwrap_or(i64::MAX);
            sent.insert((SyncKind::Movies, movie.item.id.clone()), modified);
        }
        for episode in &changes.episodes {
            let modified = i64::try_from(episode.modified).unwrap_or(i64::MAX);
            sent.insert((SyncKind::Episodes, episode.id()), modified);
        }
        for book in &changes.books {
            let modified = i64::try_from(book.item.modified).unwrap_or(i64::MAX);
            sent.insert((SyncKind::Books, book.item.id.clone()), modified);
        }
        for rating in &changes.ratings {
            sent.insert((SyncKind::Ratings, rating.id.clone()), rating.modified);
        }
        for person in &changes.people {
            let modified = i64::try_from(person.modified).unwrap_or(i64::MAX);
            sent.insert((SyncKind::People, person.id.clone()), modified);
        }
        let mut wanted: HashMap<SyncKind, Vec<String>> = HashMap::new();
        for (_, kind, item, _) in undos {
            if sent.contains_key(&(*kind, item.clone())) {
                wanted.entry(*kind).or_default().push(item.clone());
            }
        }
        let mut stored: HashMap<(SyncKind, String), i64> = HashMap::new();
        for (kind, ids) in wanted {
            for value in self.store.items_by_id(library, kind, ids).await? {
                let modified = value["modified"].as_i64().unwrap_or(0);
                let id = match kind {
                    SyncKind::Episodes => serde_json::from_value::<Episode>(value)
                        .map(|e| e.id())
                        .unwrap_or_default(),
                    _ => value["id"].as_str().unwrap_or_default().to_owned(),
                };
                stored.insert((kind, id), modified);
            }
        }
        Ok((sent.into_iter())
            .filter(|(key, modified)| stored.get(key).is_none_or(|kept| modified >= kept))
            .map(|(key, _)| key)
            .collect())
    }

    /// Gives the medias `ids` (sent without their relations) the copy's relations,
    /// without what the actions waiting did: `rebase` makes it again. Under the copy's
    /// write lock, so the copy and the queue agree.
    async fn keep_relations(
        &self,
        library: &str,
        changes: &mut Changes,
        kept: Vec<(SyncKind, String)>,
    ) -> Result<()> {
        let ids = |wanted: SyncKind| -> Vec<String> {
            (kept.iter())
                .filter(|(kind, _)| *kind == wanted)
                .map(|(_, id)| id.clone())
                .collect()
        };
        let (medias, books) = (ids(SyncKind::Medias), ids(SyncKind::Books));
        if !books.is_empty() {
            let stored: HashMap<String, ItemWithRelations<Book>> = (self
                .stored::<ItemWithRelations<Book>>(library, SyncKind::Books, books)
                .await?
                .into_iter())
            .map(|book| (book.item.id.clone(), book))
            .collect();
            for book in changes.books.iter_mut().filter(|b| b.relations.is_none()) {
                let Some(stored) = stored.get(&book.item.id) else {
                    continue;
                };
                book.relations = stored.relations.clone();
                let id = book.item.id.clone();
                (self.queue).undo_waiting(library, SyncKind::Books, &id, &[], |undo| {
                    if matches!(undo, Undo::Relations(_)) {
                        undo.undo_book(book)
                    }
                });
            }
        }
        if medias.is_empty() {
            return Ok(());
        }
        let stored: HashMap<String, MediaItem> = (self
            .stored::<MediaItem>(library, SyncKind::Medias, medias)
            .await?
            .into_iter())
        .map(|media| (media.item.id.clone(), media))
        .collect();
        for media in changes.medias.iter_mut().filter(|m| m.relations.is_none()) {
            // A media whose deletion waits: the deletion's media stands in.
            let kept = (stored.get(&media.item.id).cloned())
                .or_else(|| self.queue.deleted_media(library, &media.item.id));
            let Some(kept) = kept else {
                continue;
            };
            media.relations = kept.relations;
            let id = media.item.id.clone();
            (self.queue).undo_waiting(library, SyncKind::Medias, &id, &[], |undo| {
                if matches!(undo, Undo::Relations(_)) {
                    undo.undo_media(media)
                }
            });
        }
        Ok(())
    }

    async fn keep_viewing(&self, library: &str, changes: &mut Changes) -> Result<()> {
        if !changes.medias.is_empty() {
            let ids = changes.medias.iter().map(|m| m.item.id.clone()).collect();
            let stored: HashMap<String, Media> = (self
                .stored::<MediaItem>(library, SyncKind::Medias, ids)
                .await?
                .into_iter())
            .map(|media| (media.item.id.clone(), media.item))
            .collect();
            for media in &mut changes.medias {
                if let Some(stored) = stored.get(&media.item.id) {
                    media.item.progress = stored.progress;
                }
            }
            // The copy's progress without the actions waiting: `rebase` makes them
            // again. The page's other fields are the server's.
            for media in &mut changes.medias {
                let id = media.item.id.clone();
                (self.queue).undo_waiting(library, SyncKind::Medias, &id, &[], |undo| {
                    if matches!(undo, Undo::MediaProgress(_)) {
                        undo.undo_media(media)
                    }
                });
            }
        }
        if !changes.movies.is_empty() {
            let ids = changes.movies.iter().map(|m| m.item.id.clone()).collect();
            let stored: HashMap<String, Movie> = (self
                .stored::<ItemWithRelations<Movie>>(library, SyncKind::Movies, ids)
                .await?
                .into_iter())
            .map(|movie| (movie.item.id.clone(), movie.item))
            .collect();
            for movie in &mut changes.movies {
                if let Some(stored) = stored.get(&movie.item.id) {
                    movie.item.watched = stored.watched;
                    movie.item.progress = stored.progress;
                    movie.item.progress_modified = stored.progress_modified;
                }
                let id = movie.item.id.clone();
                (self.queue).undo_waiting(library, SyncKind::Movies, &id, &[], |undo| {
                    undo.undo_movie(&mut movie.item)
                });
            }
        }
        if !changes.episodes.is_empty() {
            let ids = changes.episodes.iter().map(Episode::id).collect();
            let stored: HashMap<String, Episode> = (self
                .stored::<Episode>(library, SyncKind::Episodes, ids)
                .await?
                .into_iter())
            .map(|episode| (episode.id(), episode))
            .collect();
            for episode in &mut changes.episodes {
                if let Some(stored) = stored.get(&episode.id()) {
                    episode.watched = stored.watched;
                    episode.progress = stored.progress;
                    episode.progress_modified = stored.progress_modified;
                }
                let id = episode.id();
                (self.queue).undo_waiting(library, SyncKind::Episodes, &id, &[], |undo| {
                    undo.undo_episode(episode)
                });
            }
        }
        if !changes.books.is_empty() {
            let ids = changes.books.iter().map(|b| b.item.id.clone()).collect();
            let stored: HashMap<String, Book> = (self
                .stored::<ItemWithRelations<Book>>(library, SyncKind::Books, ids)
                .await?
                .into_iter())
            .map(|book| (book.item.id.clone(), book.item))
            .collect();
            for book in &mut changes.books {
                if let Some(stored) = stored.get(&book.item.id) {
                    book.item.watched = stored.watched;
                }
                // Only what was copied from the copy: the rest is the server's, its
                // relations kept apart (`keep_relations`).
                let id = book.item.id.clone();
                (self.queue).undo_waiting(library, SyncKind::Books, &id, &[], |undo| {
                    if matches!(undo, Undo::Watched(_)) {
                        undo.undo_book(book)
                    }
                });
            }
        }
        Ok(())
    }

    pub(super) async fn stored<T: DeserializeOwned>(
        &self,
        library: &str,
        kind: SyncKind,
        ids: Vec<String>,
    ) -> Result<Vec<T>> {
        let values = self.store.items_by_id(library, kind, ids).await?;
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

    /// Reads the movies of a movies library, or the episodes of a shows library, again
    /// from the server, and writes those whose per-user fields changed (watched on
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
/// movies library, the episodes of a shows library.
pub(super) fn viewing_kind(kind: &LibraryType) -> Option<SyncKind> {
    match kind {
        LibraryType::Movies => Some(SyncKind::Movies),
        LibraryType::Shows => Some(SyncKind::Episodes),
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
