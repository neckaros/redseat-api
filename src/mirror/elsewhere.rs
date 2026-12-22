//! What the user did on another device: the ratings and the progress of medias, and
//! what they watched or where they stopped in a movie, an episode or a book.
//!
//! The server tells each by an event of its own, and leaves the item's `modified` alone:
//! no sync brings it. Live, the item is changed in the copy, without a read of the
//! server (a video playing elsewhere tells its position every few seconds). What was
//! missed while offline is read once per connection (`catch_up_viewing`): the medias'
//! ratings and progress changed since the last read ([`SyncState::ratings_read`],
//! [`SyncState::progress_read`]), the rest by [`Inner::refresh_viewing`].
//!
//! A change of the user's waiting here, or being sent, stays: it is made again on what
//! the server told, and discarding it gives that.

use std::collections::HashMap;
use std::time::Duration;

use super::Inner;
use super::items::Item;
use super::store::{Changes, SyncKind, SyncState};
use super::viewing::viewing_kind;
use crate::error::Result;
use crate::library::{LibraryApi, MediaItem};
use crate::types::ItemWithRelations;
use crate::types::book::Book;
use crate::types::element_type::ElementType;
use crate::types::episode::Episode;
use crate::types::media_progress::RsMediaProgress;
use crate::types::media_rating::RsMediaRating;
use crate::types::movie::Movie;
use rs_plugin_common_interfaces::MediaType;

/// Medias written at once by [`Inner::catch_up_medias`].
const CHUNK: usize = 500;
/// Reads in a row that a change of the user's overtook, before the rest waits for the
/// next connection.
const MAX_READS: usize = 3;
/// The wait before such a read is made again.
const REREAD_DELAY: Duration = Duration::from_secs(1);
/// Books of a series share these ids: the volume and the chapter tell them apart.
const SERIES_SOURCES: [&str; 4] = ["olwid", "anilist", "mangadex", "mal"];

/// What an event says of a movie, an episode or a book.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Viewed {
    /// Watched (read) at this date, `None`: not any more.
    Watched(Option<i64>),
    /// Stopped at `progress`, 0 for no position, saved at `modified`.
    Progress { progress: u64, modified: u64 },
}

/// A value of the user's of a media.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Mark {
    Rating(f32),
    Progress(usize),
}

impl Mark {
    /// Sets it; whether it changed.
    fn set(self, media: &mut MediaItem) -> bool {
        match self {
            Mark::Rating(rating) => media.item.rating.replace(rating) != Some(rating),
            Mark::Progress(progress) => media.item.progress.replace(progress) != Some(progress),
        }
    }
}

/// A media, its value and when the user gave it.
type Marked = (String, Mark, i64);

/// The rating of a media; `None` for another item's.
fn rated(rating: RsMediaRating) -> Option<Marked> {
    (rating.kind == ElementType::Media).then(|| {
        let mark = Mark::Rating(rating.rating as f32);
        (rating.ref_id, mark, rating.modified)
    })
}

fn progressed(progress: RsMediaProgress) -> Marked {
    let mark = Mark::Progress(usize::try_from(progress.progress).unwrap_or(usize::MAX));
    (progress.media_ref, mark, progress.modified)
}

/// The kinds of marks read from the server, each with its watermark.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Marks {
    Ratings,
    Progress,
}

impl Marks {
    fn watermark(self, state: &mut SyncState) -> &mut Option<i64> {
        match self {
            Marks::Ratings => &mut state.ratings_read,
            Marks::Progress => &mut state.progress_read,
        }
    }

    /// Those changed since `after`, the oldest first.
    async fn fetch(self, api: &LibraryApi, after: Option<i64>) -> Result<Vec<Marked>> {
        // Not strictly after: others may have changed in the same millisecond.
        let after = after.map(|after| after - 1);
        Ok(match self {
            Marks::Ratings => (api.get_ratings(after, Some(ElementType::Media)).await?)
                .into_iter()
                .filter_map(rated)
                .collect(),
            Marks::Progress => (api.get_progresses(after).await?)
                .into_iter()
                .map(progressed)
                .collect(),
        })
    }
}

/// Which item a history id names: `movie:imdb/tt1`, `episode:redseat/<serie>/1/2`,
/// `book:olwid/OL1W|volume:2|chapter:3` (the server's `docs/SSE.md`).
#[derive(Debug, Clone, PartialEq)]
struct HistoryId {
    source: String,
    value: String,
    /// Of an episode.
    season: u32,
    number: u32,
    /// Of a book.
    volume: Option<f64>,
    chapter: Option<f64>,
}

impl HistoryId {
    /// `None` for an id of another kind, or one that does not read.
    fn parse(kind: SyncKind, id: &str) -> Option<HistoryId> {
        let (named, rest) = id.split_once(':')?;
        let (source, value) = rest.split_once('/')?;
        let mut found = HistoryId {
            source: source.to_owned(),
            value: value.to_owned(),
            season: 0,
            number: 0,
            volume: None,
            chapter: None,
        };
        match (kind, named) {
            (SyncKind::Movies, "movie") => {}
            (SyncKind::Episodes, "episode") => {
                let mut parts = value.rsplitn(3, '/');
                found.number = parts.next()?.parse().ok()?;
                found.season = parts.next()?.parse().ok()?;
                found.value = parts.next()?.to_owned();
            }
            (SyncKind::Books, "book") => {
                let mut parts = value.split('|');
                found.value = parts.next()?.to_owned();
                for part in parts {
                    match part.split_once(':')? {
                        ("volume", volume) => found.volume = Some(volume.parse().ok()?),
                        ("chapter", chapter) => found.chapter = Some(chapter.parse().ok()?),
                        _ => return None,
                    }
                }
            }
            _ => return None,
        }
        (!found.value.is_empty()).then_some(found)
    }

    /// The field holding it (its JSON name) in an item of `kind`, and its value there;
    /// `None` when the copy has none.
    fn field(&self, kind: SyncKind) -> Option<(&'static str, String)> {
        let field = match (kind, self.source.as_str()) {
            (_, "imdb") if kind != SyncKind::Books => "imdb",
            (SyncKind::Books, "isbn13") => "isbn13",
            (SyncKind::Books, "oleid") => "openlibraryEditionId",
            (SyncKind::Books, "olwid") => "openlibraryWorkId",
            (SyncKind::Books, "gbvid") => "googleBooksVolumeId",
            (SyncKind::Books, "asin") => "asin",
            (SyncKind::Books, source) => {
                return Some(("otherids", format!("{source}:{}", self.value)));
            }
            _ => return None,
        };
        Some((field, self.value.clone()))
    }
}

impl Inner {
    /// A media's progress changed elsewhere (`media_progress`).
    pub(super) async fn media_progressed(
        &self,
        library: &str,
        progress: RsMediaProgress,
    ) -> Result<()> {
        self.mark_media(library, progressed(progress)).await
    }

    /// A media rated elsewhere (`media_rating`).
    pub(super) async fn media_rated(&self, library: &str, rating: RsMediaRating) -> Result<()> {
        match rated(rating) {
            Some(rated) => self.mark_media(library, rated).await,
            None => Ok(()),
        }
    }

    async fn mark_media(&self, library: &str, (id, mark, _): Marked) -> Result<()> {
        self.change_viewing(library, vec![id], |media| mark.set(media))
            .await
    }

    /// Movies, episodes or books watched, not watched any more, or stopped in, elsewhere
    /// (`watched`, `unwatched`, `view_progress`): in every library that has them, as the
    /// server's history is of all of them.
    pub(super) async fn viewed(
        &self,
        kind: &MediaType,
        ids: &[String],
        value: Viewed,
    ) -> Result<()> {
        let kind = match kind {
            MediaType::Movie => SyncKind::Movies,
            MediaType::Episode => SyncKind::Episodes,
            MediaType::Book => SyncKind::Books,
            _ => return Ok(()),
        };
        let ids: Vec<HistoryId> = (ids.iter())
            .filter_map(|id| HistoryId::parse(kind, id))
            .collect();
        let libraries: Vec<String> = (self.lock().libraries.iter())
            .filter(|library| viewing_kind(&library.kind) == Some(kind))
            .map(|library| library.id.clone())
            .collect();
        for library in libraries {
            let mut found: Vec<String> = Vec::new();
            for id in &ids {
                for item in self.items_of(&library, kind, id).await? {
                    if !found.contains(&item) {
                        found.push(item);
                    }
                }
            }
            match kind {
                SyncKind::Movies => {
                    let set = |movie: &mut ItemWithRelations<Movie>| {
                        let movie = &mut movie.item;
                        value.set(
                            &mut movie.watched,
                            Some((&mut movie.progress, &mut movie.progress_modified)),
                        )
                    };
                    self.change_viewing(&library, found, set).await?;
                }
                SyncKind::Episodes => {
                    let set = |episode: &mut Episode| {
                        value.set(
                            &mut episode.watched,
                            Some((&mut episode.progress, &mut episode.progress_modified)),
                        )
                    };
                    self.change_viewing(&library, found, set).await?;
                }
                _ => {
                    let set = |book: &mut ItemWithRelations<Book>| {
                        value.set(&mut book.item.watched, None)
                    };
                    self.change_viewing(&library, found, set).await?;
                }
            }
        }
        Ok(())
    }

    /// The items of `kind` in the copy of `library` that `id` names, by their ids.
    async fn items_of(&self, library: &str, kind: SyncKind, id: &HistoryId) -> Result<Vec<String>> {
        // An episode is found by its show.
        let titles = match kind {
            SyncKind::Episodes => SyncKind::Series,
            kind => kind,
        };
        let mut found = match (id.source.as_str(), id.field(kind)) {
            ("redseat", _) => vec![id.value.clone()],
            (_, Some((field, value))) => {
                // One whose deletion waits is only in the queue.
                let mut found = self.queue.held_with(library, titles, field, &value);
                found.extend((self.store.ids_with(library, titles, field, value)).await?);
                found
            }
            _ => Vec::new(),
        };
        if kind == SyncKind::Episodes {
            found = (found.into_iter())
                .map(|serie| {
                    let episode = Episode {
                        serie,
                        season: id.season,
                        number: id.number,
                        ..Default::default()
                    };
                    episode.id()
                })
                .collect();
        }
        if kind == SyncKind::Books && SERIES_SOURCES.contains(&id.source.as_str()) {
            let books =
                (self.stored_map::<ItemWithRelations<Book>>(library, found.clone())).await?;
            found.retain(|book| {
                let book = (books.get(book).cloned())
                    .or_else(|| self.queue.held::<ItemWithRelations<Book>>(library, book));
                book.is_some_and(|book| {
                    (book.item.volume, book.item.chapter) == (id.volume, id.chapter)
                })
            });
        }
        Ok(found)
    }

    /// Changes values of the user's in the items `ids` of the copy, as the server has
    /// them now (`set` says whether it changed one): told like a sync's changes. An
    /// item the copy has not is left for the sync that brings it.
    async fn change_viewing<T: Item>(
        &self,
        library: &str,
        ids: Vec<String>,
        set: impl Fn(&mut T) -> bool,
    ) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let _write = self.viewing.write.lock().await;
        let changed = self.change_viewing_locked(library, ids, set).await?;
        if changed {
            // A page read from the server before now is older than this.
            drop(self.viewing.begin());
        }
        Ok(())
    }

    /// [`Self::change_viewing`] under the copy's write lock; whether the server's value
    /// was another.
    async fn change_viewing_locked<T: Item>(
        &self,
        library: &str,
        ids: Vec<String>,
        set: impl Fn(&mut T) -> bool,
    ) -> Result<bool> {
        let mut stored = self.stored_map::<T>(library, ids.clone()).await?;
        let mut changes = Changes::default();
        for id in ids {
            // One whose deletion waits: what discarding it puts back.
            let item = stored.remove(&id).or_else(|| self.queue.held(library, &id));
            let Some(mut item) = item else {
                continue;
            };
            // What the server has: `write_rebased` makes the actions waiting again.
            self.queue
                .undo_waiting(library, T::KIND, &id, &[], |undo| item.undo(undo));
            if set(&mut item) {
                T::list_mut(&mut changes).push(item);
            }
        }
        if changes.is_empty() {
            return Ok(false);
        }
        // Generation 0: the rows keep theirs. The server did not list these items now.
        self.write_rebased(library, 0, changes).await?;
        Ok(true)
    }

    /// Writes the user's values of medias, read once `started` changes of the user's
    /// had started: `false` and nothing written when one started since or is under way.
    /// What it writes counts as a change, in `started` too.
    async fn mark_medias(
        &self,
        library: &str,
        marks: &[Marked],
        started: &mut u64,
    ) -> Result<bool> {
        let _write = self.viewing.write.lock().await;
        if !self.viewing.quiet_since(*started) {
            return Ok(false);
        }
        let ids: Vec<String> = marks.iter().map(|(id, _, _)| id.clone()).collect();
        let marks: HashMap<&str, Mark> = (marks.iter())
            .map(|(id, mark, _)| (id.as_str(), *mark))
            .collect();
        let set = |media: &mut MediaItem| {
            (marks.get(media.item.id.as_str())).is_some_and(|mark| mark.set(media))
        };
        if self.change_viewing_locked(library, ids, set).await? {
            // A page or an event read from the server before now is older than this.
            drop(self.viewing.begin());
            *started += 1;
        }
        Ok(true)
    }

    /// The ratings and the progress of medias changed since the last time: read from the
    /// server and written ([`self`]).
    pub(super) async fn catch_up_medias(&self, api: &LibraryApi) -> Result<()> {
        for kind in [Marks::Ratings, Marks::Progress] {
            self.catch_up_marks(api, kind).await?;
        }
        Ok(())
    }

    async fn catch_up_marks(&self, api: &LibraryApi, kind: Marks) -> Result<()> {
        let library = api.id();
        // None before the first sync: it brings them.
        let Some(mut state) = self.store.sync_state(library).await? else {
            return Ok(());
        };
        let before = *kind.watermark(&mut state);
        let mut reached = before;
        'read: for read in 0..MAX_READS {
            if read > 0 {
                // The user's changes on their way to the server get there meanwhile.
                self.runtime.sleep(REREAD_DELAY).await;
            }
            let mut started = self.viewing.started();
            let marks = kind.fetch(api, reached).await?;
            for chunk in marks.chunks(CHUNK) {
                if !self.mark_medias(library, chunk, &mut started).await? {
                    // A change came meanwhile: these may be older.
                    continue 'read;
                }
                reached = reached.max(chunk.last().map(|(_, _, modified)| *modified));
            }
            break;
        }
        if reached != before {
            *kind.watermark(&mut state) = reached;
            self.store.set_sync_state(library, state).await?;
        }
        Ok(())
    }
}

impl Viewed {
    /// Sets it in an item (a book has no position); whether it changed.
    fn set(
        self,
        watched: &mut Option<i64>,
        position: Option<(&mut Option<u64>, &mut Option<u64>)>,
    ) -> bool {
        match (self, position) {
            (Viewed::Watched(date), _) => std::mem::replace(watched, date) != date,
            (Viewed::Progress { progress, modified }, Some((stored, saved))) => {
                // The same position saved again is newer: Continue Watching goes by it.
                let progress = (progress > 0).then_some(progress);
                let modified = progress.map(|_| modified);
                let changed = (*stored, *saved) != (progress, modified);
                (*stored, *saved) = (progress, modified);
                changed
            }
            (Viewed::Progress { .. }, None) => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{HistoryId, SyncKind};

    #[test]
    fn history_ids_name_a_title() {
        let parse = |kind, id: &str| {
            HistoryId::parse(kind, id).map(|id| (id.field(kind), id.value, id.season, id.number))
        };
        let imdb = |id: &str| Some(("imdb", id.to_owned()));
        assert_eq!(
            parse(SyncKind::Movies, "movie:imdb/tt1"),
            Some((imdb("tt1"), "tt1".into(), 0, 0))
        );
        assert_eq!(
            parse(SyncKind::Movies, "movie:redseat/m1"),
            Some((None, "m1".into(), 0, 0))
        );
        assert_eq!(
            parse(SyncKind::Episodes, "episode:imdb/tt2/1/12"),
            Some((imdb("tt2"), "tt2".into(), 1, 12))
        );
        let other = Some(("otherids", "guide:7".to_owned()));
        assert_eq!(
            parse(SyncKind::Books, "book:guide/7"),
            Some((other, "7".into(), 0, 0))
        );
        let book = HistoryId::parse(SyncKind::Books, "book:olwid/OL1W|volume:2|chapter:2.5");
        let book = book.expect("a book");
        assert_eq!((book.volume, book.chapter), (Some(2.), Some(2.5)));
        assert_eq!(
            book.field(SyncKind::Books),
            Some(("openlibraryWorkId", "OL1W".to_owned()))
        );
        for wrong in ["movie:imdb/", "episode:imdb/tt1/1", "imdb:tt1", "movie", ""] {
            assert_eq!(HistoryId::parse(SyncKind::Movies, wrong), None, "{wrong}");
        }
        assert_eq!(
            HistoryId::parse(SyncKind::Episodes, "episode:imdb/tt1/x/1"),
            None
        );
    }
}
