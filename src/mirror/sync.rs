//! The sync of one library and the live events. Port of the phone app's
//! `syncLibraryContent`, `runLibraryMediaSync`, `syncDeletedItems` (`sync.ts`) and
//! `process*Events` (`sse-sync.ts`).

use std::collections::HashSet;
#[cfg(not(target_arch = "wasm32"))]
use std::path::PathBuf;
use std::sync::Arc;

use super::elsewhere::Viewed;
use super::store::{
    Changes, ItemIds, Removal, SyncKind, SyncState, ThumbRecord, TitleRating, Written,
};
use super::thumbs::stored_name;
use super::{Inner, LibrarySyncState, MirrorEvent, OVERLAP_MS, PAGE_SIZE, SyncProgress};
use crate::client::now_ms;
use crate::error::{Error, Result};
use crate::events::ServerEvent;
use crate::library::LibraryApi;
use crate::types::ElementAction;
use crate::types::book::BookQuery;
use crate::types::channel::{Channel, ChannelQuery};
use crate::types::deleted::DeletedQuery;
use crate::types::element_type::ElementType;
use crate::types::episode::EpisodeQuery;
use crate::types::library::{LibrarySocketMessage, LibraryType};
use crate::types::media::{Media, MediaQuery, RsSort, SqlOrder};
use crate::types::movie::MovieQuery;
use crate::types::person::PeopleQuery;
use crate::types::serie::SerieQuery;
use crate::types::tag::TagQuery;

/// One page of a list.
pub(super) struct Page {
    pub(super) changes: Changes,
    pub(super) len: usize,
    /// The ids, in order: the first identifies the page (to notice a server that
    /// ignores `offset`), the last must be in the next page (see `PAGE_OVERLAP`).
    pub(super) ids: Vec<String>,
    /// The largest `modified` (or deletion date) in it.
    max: i64,
}

/// Items each page of a list reads again from the previous one. Lists page by
/// position: an item deleted or moved on the server between two pages shifts the
/// rest, which would skip one. Reading the end of the previous page again absorbs up
/// to this many shifts, and the previous page's last item must be in the new page.
pub(super) const PAGE_OVERLAP: u32 = 50;
/// Scans of a list started again when it shifted more than `PAGE_OVERLAP`, before
/// the sync fails (and is retried later).
const MAX_SCAN_RESTARTS: usize = 3;

impl Page {
    fn new<T>(
        items: Vec<T>,
        id: impl Fn(&T) -> String,
        modified: impl Fn(&T) -> i64,
        into: impl FnOnce(Vec<T>) -> Changes,
    ) -> Page {
        Page {
            len: items.len(),
            ids: items.iter().map(&id).collect(),
            max: items.iter().map(&modified).max().unwrap_or(0),
            changes: into(items),
        }
    }
}

/// `after` for a watermark: the watermark minus the overlap. `None` without one.
fn after(watermark: Option<i64>) -> Option<i64> {
    watermark
        .filter(|w| *w > 0)
        .map(|w| (w - OVERLAP_MS).max(0))
}

/// The kind a deletion is about.
fn deleted_kind(kind: &ElementType) -> Option<SyncKind> {
    Some(match kind {
        ElementType::Media => SyncKind::Medias,
        ElementType::Tag => SyncKind::Tags,
        ElementType::Person => SyncKind::People,
        ElementType::Serie => SyncKind::Series,
        ElementType::Movie => SyncKind::Movies,
        ElementType::Episode => SyncKind::Episodes,
        ElementType::Book => SyncKind::Books,
        _ => return None,
    })
}

/// The version of a media's thumbnail: a new thumbnail changes it.
pub(super) fn thumb_version(media: &Media) -> String {
    format!(
        "{}:{}",
        media.thumbv.unwrap_or(0),
        media.thumbsize.unwrap_or(0)
    )
}

/// What the server sends for one page of a kind other than medias.
pub(super) async fn fetch_page(
    api: &LibraryApi,
    kind: SyncKind,
    after: Option<i64>,
    offset: u32,
) -> Result<Page> {
    let limit = Some(PAGE_SIZE);
    let offset = Some(offset);
    Ok(match kind {
        SyncKind::Tags => {
            let query = TagQuery {
                after,
                limit,
                offset,
                ..Default::default()
            };
            Page::new(
                api.get_tags(&query).await?,
                |t| t.id.clone(),
                |t| t.modified as i64,
                |tags| Changes {
                    tags,
                    ..Default::default()
                },
            )
        }
        SyncKind::People => {
            let query = PeopleQuery {
                after,
                limit,
                offset,
                ..Default::default()
            };
            Page::new(
                api.get_people(&query).await?,
                |p| p.id.clone(),
                |p| p.modified as i64,
                |people| Changes {
                    people,
                    ..Default::default()
                },
            )
        }
        SyncKind::Series => {
            let query = SerieQuery {
                after,
                limit,
                offset,
                ..Default::default()
            };
            Page::new(
                api.get_series(&query).await?,
                |s| s.item.id.clone(),
                |s| s.item.modified as i64,
                |series| Changes {
                    series,
                    ..Default::default()
                },
            )
        }
        SyncKind::Movies => {
            let query = MovieQuery {
                after,
                limit,
                offset,
                ..Default::default()
            };
            Page::new(
                api.get_movies(&query).await?,
                |m| m.item.id.clone(),
                |m| m.item.modified as i64,
                |movies| Changes {
                    movies,
                    ..Default::default()
                },
            )
        }
        SyncKind::Episodes => {
            let query = EpisodeQuery {
                after,
                limit,
                offset,
                ..Default::default()
            };
            Page::new(
                api.get_episodes(&query).await?,
                |e| e.id(),
                |e| e.modified as i64,
                |episodes| Changes {
                    episodes,
                    ..Default::default()
                },
            )
        }
        SyncKind::Books => {
            let query = BookQuery {
                after,
                limit,
                offset,
                ..Default::default()
            };
            Page::new(
                api.get_books(&query).await?,
                |b| b.item.id.clone(),
                |b| b.item.modified as i64,
                |books| Changes {
                    books,
                    ..Default::default()
                },
            )
        }
        SyncKind::Deleted => {
            let query = DeletedQuery {
                after,
                order: SqlOrder::ASC,
                limit,
                offset,
                ..Default::default()
            };
            let deleted = api.get_deleted(&query).await?;
            Page {
                len: deleted.len(),
                ids: deleted
                    .iter()
                    .map(|d| format!("{}:{}", d.id, d.date))
                    .collect(),
                max: deleted.iter().map(|d| d.date).max().unwrap_or(0),
                changes: Changes {
                    removed: deleted
                        .into_iter()
                        .filter_map(|d| {
                            deleted_kind(&d.kind).map(|kind| Removal {
                                kind,
                                id: d.id,
                                date: Some(d.date),
                            })
                        })
                        .collect(),
                    ..Default::default()
                },
            }
        }
        SyncKind::Ratings => {
            // All at once (the server pages them not): a second page, the same,
            // ends the scan. Only those of movies, shows and books are kept.
            let ratings = api.get_ratings(after, None).await?;
            Page {
                len: ratings.len(),
                ids: (ratings.iter())
                    .map(|r| TitleRating::key(&r.kind, &r.ref_id))
                    .collect(),
                max: ratings.iter().map(|r| r.modified).max().unwrap_or(0),
                changes: Changes {
                    ratings: (ratings.into_iter())
                        .filter_map(TitleRating::from_server)
                        .collect(),
                    ..Default::default()
                },
            }
        }
        SyncKind::Channels => {
            // No `after`: the server lists them all, by number then name.
            let query = ChannelQuery {
                limit,
                offset,
                ..Default::default()
            };
            Page::new(
                api.get_channels(&query).await?,
                |c| c.id.clone(),
                |c| c.modified.unwrap_or(0),
                |channels| Changes {
                    channels,
                    ..Default::default()
                },
            )
        }
        SyncKind::Medias => {
            return Err(Error::transport("medias are not synced by offset"));
        }
    })
}

/// Whether a library has channels: live TV.
fn has_channels(api: &LibraryApi) -> bool {
    api.library().kind == LibraryType::Iptv
}

/// Whether a library has titles the user rates: movies, shows or books.
fn has_rated_titles(api: &LibraryApi) -> bool {
    matches!(
        api.library().kind,
        LibraryType::Movies | LibraryType::Shows | LibraryType::Books
    )
}

impl Inner {
    fn progress(
        &self,
        library: &str,
        kind: SyncKind,
        fetched: u64,
        total: Option<u64>,
        full: bool,
    ) {
        self.set_status(
            library,
            LibrarySyncState::Syncing(SyncProgress {
                library: library.to_owned(),
                kind,
                fetched,
                total,
                full,
            }),
        );
    }

    /// Tells what a write changed, after removing the thumbnails of removed medias.
    pub(super) async fn told(&self, library: &str, written: Written) -> Result<()> {
        if written.is_empty() {
            // Only stamps: the copy already had these or newer.
            return Ok(());
        }
        let removed_medias = (written.get(&SyncKind::Medias))
            .map(|ids| ids.removed.iter().cloned().collect())
            .unwrap_or_default();
        self.forget_thumbs(library, removed_medias).await?;
        self.emit(MirrorEvent::Changed {
            library: library.to_owned(),
            changes: written,
        });
        Ok(())
    }

    async fn forget_thumbs(&self, library: &str, medias: Vec<String>) -> Result<()> {
        if medias.is_empty() {
            return Ok(());
        }
        let records = (self.store.thumbs(library, medias.clone(), false)).await?;
        for record in &records {
            (self.thumbs)
                .remove(library, &record.media, &record.version)
                .await;
        }
        self.store.remove_thumbs(library, medias).await
    }

    /// Removes what a full sync of `kind` did not bring back.
    async fn sweep(&self, library: &str, kind: SyncKind, generation: i64) -> Result<()> {
        let removed = self.store.sweep(library, kind, generation).await?;
        if removed.is_empty() {
            return Ok(());
        }
        if kind == SyncKind::Medias {
            self.forget_thumbs(library, removed.clone()).await?;
        }
        let mut changes = Written::new();
        for key in &removed {
            // A rating's movie, show or book changes too (see the store's writes).
            if let Some((title_kind, title)) = TitleRating::parse_key(key) {
                (changes.entry(title_kind).or_default().updated).insert(title.to_owned());
            }
        }
        let ids = ItemIds {
            removed: removed.into_iter().collect(),
            ..ItemIds::default()
        };
        changes.insert(kind, ids);
        self.emit(MirrorEvent::Changed {
            library: library.to_owned(),
            changes,
        });
        Ok(())
    }

    /// Stamps the ratings the actions waiting or failed make, so the sweep keeps them:
    /// the server does not list a rating of a title it has none of yet.
    async fn keep_unsent_ratings(&self, library: &str, generation: i64) -> Result<()> {
        let keys = self.queue.rated(library);
        if keys.is_empty() {
            return Ok(());
        }
        let _write = self.viewing.write.lock().await;
        let ratings = (self.stored::<TitleRating>(library, SyncKind::Ratings, keys)).await?;
        if !ratings.is_empty() {
            // The same rows again: only stamped.
            let changes = Changes {
                ratings,
                ..Default::default()
            };
            self.store.apply(library, generation, changes).await?;
        }
        Ok(())
    }

    /// Syncs one library: every kind, then the deletions. Gives the kinds it fetched in
    /// full (those without a watermark).
    pub(super) async fn sync_library(&self, api: &LibraryApi) -> Result<Vec<SyncKind>> {
        let library = api.id();
        let reread = self.lock().reread.contains(library);
        let database_restored = api.library().database_restored;
        let mut state = match self.store.sync_state(library).await? {
            Some(state) if !reread && state.database_restored == database_restored => state,
            before => {
                // First sync, a lost state, asked by the user, or a database restored: one
                // full repair.
                let before = before.map_or(0, |state| state.generation);
                let state = SyncState {
                    generation: now_ms().max(before + 1),
                    database_restored,
                    ..Default::default()
                };
                self.store.set_sync_state(library, state.clone()).await?;
                if reread {
                    self.lock().reread.remove(library);
                }
                state
            }
        };
        let full = (SyncKind::ALL.into_iter())
            .filter(|kind| !state.watermarks.contains_key(kind))
            .collect();
        for kind in SyncKind::ALL {
            match kind {
                SyncKind::Medias => self.sync_medias(api, &mut state).await?,
                SyncKind::Ratings if !has_rated_titles(api) => {}
                SyncKind::Channels if !has_channels(api) => {}
                _ => self.sync_list(api, kind, &mut state).await?,
            }
        }
        Ok(full)
    }

    /// Syncs a kind paged by `limit` and `offset` (every kind but medias).
    async fn sync_list(
        &self,
        api: &LibraryApi,
        kind: SyncKind,
        state: &mut SyncState,
    ) -> Result<()> {
        let library = api.id();
        // Channels: always in full (see `SyncKind::Channels`), so the sweep removes
        // those the server no longer has.
        let watermark = (kind != SyncKind::Channels)
            .then(|| state.watermarks.get(&kind).copied())
            .flatten();
        let full = watermark.is_none();
        let after = after(watermark);
        // Channels: a stamp of their own at each pass, newer than the rows of the
        // last one, so the sweep removes what this one did not read again.
        let generation = match kind {
            SyncKind::Channels => now_ms().max(state.generation),
            _ => state.generation,
        };
        let mut restarts = 0;
        let max = 'scan: loop {
            let mut max = watermark.unwrap_or(0);
            let mut offset: u32 = 0;
            let mut fetched: u64 = 0;
            // The first and last ids of the previous page.
            let mut previous: Option<(String, String)> = None;
            loop {
                self.progress(library, kind, fetched, None, full);
                let started = self.viewing.started();
                let page = fetch_page(api, kind, after, offset).await?;
                let mut fresh = page.len;
                if let Some((first, last)) = &previous {
                    if page.ids.first() == Some(first) {
                        // A server that ignores `offset` sent the first page again.
                        break 'scan max;
                    }
                    match page.ids.iter().position(|id| id == last) {
                        Some(at) => fresh = page.len - at - 1,
                        None => {
                            // Shifted past the overlap: an item may have been skipped.
                            restarts += 1;
                            if restarts > MAX_SCAN_RESTARTS {
                                return Err(Error::malformed(
                                    format!(
                                        "the {} list kept changing during the sync",
                                        kind.name()
                                    ),
                                    None,
                                ));
                            }
                            continue 'scan;
                        }
                    }
                }
                if page.len == 0 {
                    break 'scan max;
                }
                max = max.max(page.max);
                fetched += fresh as u64;
                let len = page.len;
                previous = page.ids.first().cloned().zip(page.ids.last().cloned());
                (self.write_fetched(library, generation, page.changes, started, HashSet::new()))
                    .await?;
                if len < PAGE_SIZE as usize {
                    break 'scan max;
                }
                offset += len as u32 - PAGE_OVERLAP;
            }
        };
        if full && kind == SyncKind::Ratings {
            self.keep_unsent_ratings(library, state.generation).await?;
        }
        if full && kind != SyncKind::Deleted {
            self.sweep(library, kind, generation).await?;
        }
        if kind == SyncKind::Channels {
            return Ok(());
        }
        state.watermarks.insert(kind, max);
        self.store.set_sync_state(library, state.clone()).await
    }

    /// Syncs the medias, by modified date with the server's page keys, so an
    /// interrupted sync resumes where it stopped.
    async fn sync_medias(&self, api: &LibraryApi, state: &mut SyncState) -> Result<()> {
        let library = api.id();
        let kind = SyncKind::Medias;
        let watermark = state.watermarks.get(&kind).copied();
        let full = watermark.is_none();
        let start = after(watermark);
        // `<modified>|` with an empty id: every media modified at or after it.
        let mut page_key = match start {
            Some(after) => Some(format!("{after}|")),
            None if full => state.media_resume.clone(),
            None => None,
        };
        let count_query = MediaQuery {
            sort: RsSort::Modified,
            after: start,
            ..Default::default()
        };
        let total = api.count_medias(&count_query).await.ok();
        let mut max = watermark.unwrap_or(0);
        let mut fetched: u64 = 0;
        loop {
            self.progress(library, kind, fetched, total, full);
            let query = MediaQuery {
                sort: RsSort::Modified,
                order: SqlOrder::ASC,
                limit: Some(PAGE_SIZE as usize),
                page_key: page_key.clone(),
                ..Default::default()
            };
            // Noted before the page is read, like the other kinds' (`write_fetched`).
            let started = self.viewing.started();
            let medias = api.get_medias(&query).await?;
            let Some(last) = medias.last() else {
                break;
            };
            let next = format!("{}|{}", last.item.modified.unwrap_or(0), last.item.id);
            if page_key.as_deref() == Some(next.as_str()) {
                return Err(Error::malformed(
                    "the server's media pages do not advance",
                    None,
                ));
            }
            max = max.max(
                medias
                    .iter()
                    .filter_map(|m| m.item.modified)
                    .max()
                    .unwrap_or(0),
            );
            fetched += medias.len() as u64;
            let changes = Changes {
                medias,
                ..Default::default()
            };
            (self.write_fetched(library, state.generation, changes, started, HashSet::new()))
                .await?;
            if full {
                state.media_resume = Some(next.clone());
            } else {
                state.watermarks.insert(kind, max);
            }
            self.store.set_sync_state(library, state.clone()).await?;
            page_key = Some(next);
        }
        if full {
            self.sweep(library, kind, state.generation).await?;
            state.media_resume = None;
        }
        state.watermarks.insert(kind, max);
        self.store.set_sync_state(library, state.clone()).await
    }

    /// Applies a live event of a mirrored library.
    pub(super) async fn apply_event(self: &Arc<Self>, event: ServerEvent) -> Result<()> {
        // The event may be older than a change of the user's made since it came.
        let started = self.viewing.started();
        fn split<T>(
            items: Vec<T>,
            kind: SyncKind,
            action: impl Fn(&T) -> &ElementAction,
            id: impl Fn(&T) -> String,
        ) -> (Vec<T>, Vec<Removal>) {
            let mut kept = Vec::new();
            let mut removed = Vec::new();
            for item in items {
                if *action(&item) == ElementAction::Deleted {
                    removed.push(Removal {
                        kind,
                        id: id(&item),
                        date: None,
                    });
                } else {
                    kept.push(item);
                }
            }
            (kept, removed)
        }

        // A live media update that left its relations out: synced again, to read them.
        let mut catch_up = false;
        // The items sent without their relations: the copy's stay.
        let mut relations_kept = HashSet::new();
        let (library, changes) = match event {
            ServerEvent::Library(LibrarySocketMessage { action, library }) => {
                return if action == ElementAction::Deleted {
                    self.remove_library(&library.id).await
                } else {
                    self.keep_library(library).await
                };
            }
            ServerEvent::Medias(message) => {
                let (kept, removed) = split(
                    message.medias,
                    SyncKind::Medias,
                    |m| &m.action,
                    |m| m.media.item.id.clone(),
                );
                let mut medias = Vec::with_capacity(kept.len());
                for change in kept {
                    let media = change.media;
                    // From the server's database, no relations means none. But some
                    // events (the server's update of several medias) leave them out,
                    // even ones the update added: the stored ones stay
                    // (`write_fetched`), and a sync of the library reads the real ones
                    // back.
                    if media.relations.is_none() {
                        relations_kept.insert((SyncKind::Medias, media.item.id.clone()));
                        catch_up = true;
                    }
                    medias.push(media);
                }
                (
                    message.library,
                    Changes {
                        medias,
                        removed,
                        ..Default::default()
                    },
                )
            }
            ServerEvent::Tags(message) => {
                let (kept, removed) = split(
                    message.tags,
                    SyncKind::Tags,
                    |t| &t.action,
                    |t| t.tag.id.clone(),
                );
                (
                    message.library,
                    Changes {
                        tags: kept.into_iter().map(|t| t.tag).collect(),
                        removed,
                        ..Default::default()
                    },
                )
            }
            ServerEvent::People(message) => {
                let (kept, removed) = split(
                    message.people,
                    SyncKind::People,
                    |p| &p.action,
                    |p| p.person.id.clone(),
                );
                (
                    message.library,
                    Changes {
                        people: kept.into_iter().map(|p| p.person).collect(),
                        removed,
                        ..Default::default()
                    },
                )
            }
            ServerEvent::Series(message) => {
                let (kept, removed) = split(
                    message.series,
                    SyncKind::Series,
                    |s| &s.action,
                    |s| s.serie.item.id.clone(),
                );
                // Its relations are left out, as a book's.
                for change in &kept {
                    if change.serie.relations.is_none() {
                        relations_kept.insert((SyncKind::Series, change.serie.item.id.clone()));
                        catch_up = true;
                    }
                }
                // What the server took out of a show removed, its events do not tell.
                catch_up |= !removed.is_empty();
                (
                    message.library,
                    Changes {
                        series: kept.into_iter().map(|s| s.serie).collect(),
                        removed,
                        ..Default::default()
                    },
                )
            }
            ServerEvent::Movies(message) => {
                let (kept, removed) = split(
                    message.movies,
                    SyncKind::Movies,
                    |m| &m.action,
                    |m| m.movie.item.id.clone(),
                );
                // Its relations are left out, as a book's.
                for change in &kept {
                    if change.movie.relations.is_none() {
                        relations_kept.insert((SyncKind::Movies, change.movie.item.id.clone()));
                        catch_up = true;
                    }
                }
                (
                    message.library,
                    Changes {
                        movies: kept.into_iter().map(|m| m.movie).collect(),
                        removed,
                        ..Default::default()
                    },
                )
            }
            ServerEvent::Episodes(message) => {
                let (kept, removed) = split(
                    message.episodes,
                    SyncKind::Episodes,
                    |e| &e.action,
                    |e| e.episode.id(),
                );
                (
                    message.library,
                    Changes {
                        episodes: kept.into_iter().map(|e| e.episode).collect(),
                        removed,
                        ..Default::default()
                    },
                )
            }
            ServerEvent::Books(message) => {
                let (kept, removed) = split(
                    message.books,
                    SyncKind::Books,
                    |b| &b.action,
                    |b| b.book.item.id.clone(),
                );
                // An update of a book's (its tags, people...) leaves its relations out,
                // like the server's update of several medias.
                for change in &kept {
                    if change.book.relations.is_none() {
                        relations_kept.insert((SyncKind::Books, change.book.item.id.clone()));
                        catch_up = true;
                    }
                }
                (
                    message.library,
                    Changes {
                        books: kept.into_iter().map(|b| b.book).collect(),
                        removed,
                        ..Default::default()
                    },
                )
            }
            // The user's own (the server tells each user theirs), here and below.
            ServerEvent::MediaRating(message) => {
                let Some(rating) = TitleRating::from_server(message.rating.clone()) else {
                    return self.media_rated(&message.library, message.rating).await;
                };
                (
                    message.library,
                    Changes {
                        ratings: vec![rating],
                        ..Default::default()
                    },
                )
            }
            ServerEvent::MediaProgress(message) => {
                return (self.media_progressed(&message.library, message.progress)).await;
            }
            ServerEvent::Watched(watched) => {
                let value = Viewed::Watched(Some(watched.date));
                return self.viewed(&watched.kind, &[watched.id], value).await;
            }
            ServerEvent::Unwatched(unwatched) => {
                let value = Viewed::Watched(None);
                return self.viewed(&unwatched.kind, &unwatched.ids, value).await;
            }
            ServerEvent::ViewProgress(position) => {
                let value = Viewed::Progress {
                    progress: position.progress,
                    modified: position.modified,
                };
                return self.viewed(&position.kind, &[position.id], value).await;
            }
            ServerEvent::Channels(message) => {
                let (kept, removed) = split(
                    message.channels,
                    SyncKind::Channels,
                    |c| &c.action,
                    |c| c.channel.id.clone(),
                );
                // A playlist refresh tells its channels without their streams: the
                // library's sync reads them again (every channel, every time). So does
                // a removal: a pass reading the list now may write the channel back,
                // and the next one sweeps it.
                let (whole, partial): (Vec<Channel>, Vec<Channel>) = (kept.into_iter())
                    .map(|c| c.channel)
                    .partition(|c| c.variants.is_some());
                catch_up = !partial.is_empty() || !removed.is_empty();
                (
                    message.library,
                    Changes {
                        channels: whole,
                        removed,
                        ..Default::default()
                    },
                )
            }
            _ => return Ok(()),
        };
        if self.library(&library).is_none() {
            return Ok(());
        }
        // Stamped like the sync's rows, so a full sync running now keeps them.
        let mut generation = self
            .store
            .sync_state(&library)
            .await?
            .map_or(0, |state| state.generation);
        // Channels: at least as new as the stamp of a channel pass running now (see
        // `sync_list`), so its sweep keeps a channel added after it read the list.
        if !changes.channels.is_empty() {
            generation = generation.max(now_ms());
        }
        (self.write_fetched(&library, generation, changes, started, relations_kept)).await?;
        if catch_up {
            self.enqueue(&library, false);
        }
        Ok(())
    }

    /// The thumbnail as stored on the server (encrypted in an encrypted library): from
    /// the disk cache, or fetched and cached.
    pub(super) async fn thumb_raw(
        self: &Arc<Self>,
        library: &str,
        media: &Media,
    ) -> Result<Vec<u8>> {
        let id = &media.id;
        self.cached_image(library, id, thumb_version(media), |api| async move {
            api.get_thumb_raw(id).await
        })
        .await
    }

    /// The file of a media's thumbnail as stored on the server: from the disk cache,
    /// or fetched and cached. `None` when it could not be stored, or the thumbnail
    /// store has no files.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) async fn thumb_file(
        self: &Arc<Self>,
        library: &str,
        media: &Media,
    ) -> Result<Option<PathBuf>> {
        let key = media.id.as_str();
        let fetch = |api: LibraryApi| async move { api.get_thumb_raw(key).await };
        self.image_file(library, key, thumb_version(media), fetch)
            .await
    }

    /// The file of the image cached under `key` at `version`, or else fetched with
    /// `fetch` and cached, as [`Self::cached_image`] does, without reading it. `None`
    /// when the server has none (cached as empty), when it could not be stored, or
    /// when the thumbnail store has no files.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) async fn image_file<F, Fut>(
        self: &Arc<Self>,
        library: &str,
        key: &str,
        version: String,
        fetch: F,
    ) -> Result<Option<PathBuf>>
    where
        F: FnOnce(LibraryApi) -> Fut,
        Fut: std::future::Future<Output = Result<Vec<u8>>>,
    {
        if !self.thumbs.has_paths() {
            return Ok(None);
        }
        if let Some(file) = self.cached_file(library, key, &version).await? {
            return Ok(file);
        }
        let fetching = self.thumbs.fetch_lock(library, key);
        let _fetching = fetching.lock().await;
        // Another caller may have fetched it meanwhile.
        if let Some(file) = self.cached_file(library, key, &version).await? {
            return Ok(file);
        }
        let (data, stored) = (self.fetch_image(library, key, version.clone(), fetch)).await?;
        if !stored || data.is_empty() {
            return Ok(None);
        }
        // Gone already when the cache's limit is smaller than it.
        Ok(self.thumbs.path(library, key, &version).await)
    }

    /// The files of the thumbnails of `medias` cached at their current version, in
    /// order, without fetching any: one store query for all of them.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) async fn cached_thumb_files(
        &self,
        library: &str,
        medias: &[Media],
    ) -> Result<Vec<Option<PathBuf>>> {
        let wanted: Vec<(String, String)> = (medias.iter())
            .map(|media| (media.id.clone(), thumb_version(media)))
            .collect();
        self.cached_files(library, &wanted).await
    }

    /// The files of the images cached under each key at its version (`wanted`), in
    /// order, without fetching any, marking them used: one store query for all of
    /// them. `None` for one missing, outdated, cached as none (empty) or whose file is
    /// gone.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) async fn cached_files(
        &self,
        library: &str,
        wanted: &[(String, String)],
    ) -> Result<Vec<Option<PathBuf>>> {
        let mut files = vec![None; wanted.len()];
        if wanted.is_empty() || !self.thumbs.has_paths() {
            return Ok(files);
        }
        let mut keys: Vec<String> = wanted.iter().map(|(key, _)| key.clone()).collect();
        keys.sort();
        keys.dedup();
        let records: std::collections::HashMap<String, ThumbRecord> =
            (self.store.thumbs(library, keys, true).await?.into_iter())
                .map(|record| (record.media.clone(), record))
                .collect();
        let current: Vec<(usize, &str, &str)> = (wanted.iter().enumerate())
            .filter(|(_, (key, version))| {
                (records.get(key)).is_some_and(|r| &r.version == version && r.size > 0)
            })
            .map(|(index, (key, version))| (index, key.as_str(), version.as_str()))
            .collect();
        let thumbs: Vec<(&str, &str)> = (current.iter())
            .map(|(_, key, version)| (*key, *version))
            .collect();
        let paths = self.thumbs.paths(library, &thumbs).await;
        for ((index, _, _), path) in current.iter().zip(paths) {
            files[*index] = path;
        }
        Ok(files)
    }

    /// The image of `key` cached at `version`: `Some(None)` when it is cached as none
    /// (the server has none), `Some(Some(file))` when its file is there, `None` when it
    /// must be fetched.
    #[cfg(not(target_arch = "wasm32"))]
    async fn cached_file(
        &self,
        library: &str,
        key: &str,
        version: &str,
    ) -> Result<Option<Option<PathBuf>>> {
        match self.store.thumb(library, key).await? {
            Some(record) if record.version == version && record.size == 0 => Ok(Some(None)),
            Some(record) if record.version == version => {
                Ok((self.thumbs.path(library, key, version).await).map(Some))
            }
            _ => Ok(None),
        }
    }

    /// The bytes of the image of `key` cached at `version`, when they are there.
    async fn cached_bytes(
        &self,
        library: &str,
        key: &str,
        version: &str,
    ) -> Result<Option<Vec<u8>>> {
        match self.store.thumb(library, key).await? {
            Some(record) if record.version == version => {
                Ok(self.thumbs.read(library, key, version).await)
            }
            _ => Ok(None),
        }
    }

    /// An image cached with the thumbnails under `key` (a media's id, or a key of
    /// [`super::ItemImage`]): from the disk when its record has `version`, or else
    /// fetched with `fetch` and cached, within the cache's size limit. Two callers
    /// asking for the same one at once download it once.
    pub(super) async fn cached_image<F, Fut>(
        self: &Arc<Self>,
        library: &str,
        key: &str,
        version: String,
        fetch: F,
    ) -> Result<Vec<u8>>
    where
        F: FnOnce(LibraryApi) -> Fut,
        Fut: std::future::Future<Output = Result<Vec<u8>>>,
    {
        if let Some(data) = self.cached_bytes(library, key, &version).await? {
            return Ok(data);
        }
        let fetching = self.thumbs.fetch_lock(library, key);
        let _fetching = fetching.lock().await;
        // Another caller may have fetched it meanwhile.
        if let Some(data) = self.cached_bytes(library, key, &version).await? {
            return Ok(data);
        }
        Ok(self.fetch_image(library, key, version, fetch).await?.0)
    }

    /// Fetches an image with `fetch` and caches it, within the cache's size limit: its
    /// bytes, and whether they were stored.
    async fn fetch_image<F, Fut>(
        &self,
        library: &str,
        key: &str,
        version: String,
        fetch: F,
    ) -> Result<(Vec<u8>, bool)>
    where
        F: FnOnce(LibraryApi) -> Fut,
        Fut: std::future::Future<Output = Result<Vec<u8>>>,
    {
        let api = self.api(library).ok_or_else(super::not_connected)?;
        let data = fetch(api).await?;
        // A thumbnail that cannot be cached (its file is locked, the disk is full...)
        // is still shown; its record keeps describing what is on disk, and the next
        // read downloads it again.
        let stored = (self.publish_thumb(library, key, version, &data).await).is_ok();
        if stored {
            self.evict_thumbs().await?;
        }
        Ok((data, stored))
    }

    /// Stores a downloaded thumbnail and its version record as one step per media,
    /// then removes the file of the version it replaces (its name differs: see
    /// [`stored_name`]). Two downloads of different versions can finish in any order;
    /// without the lock, one's file and the other's record could end up together, and
    /// old bytes would pass for the current version. With it, the last publication wins
    /// whole: if that is the older version, the next read of the current one sees the
    /// mismatch and downloads again.
    pub(super) async fn publish_thumb(
        &self,
        library: &str,
        key: &str,
        version: String,
        data: &[u8],
    ) -> Result<()> {
        let _publishing = self.thumbs.publish_lock(library, key).lock().await;
        let previous = (self
            .store
            .thumbs(library, vec![key.to_owned()], false)
            .await?)
            .pop()
            .map(|record| record.version);
        // Whether this file is another one than the previous version's.
        let new_file = (previous.as_ref())
            .is_none_or(|old| stored_name(key, old) != stored_name(key, &version));
        self.thumbs.write(library, key, &version, data).await?;
        let recorded = self
            .store
            .put_thumb(ThumbRecord {
                library: library.to_owned(),
                media: key.to_owned(),
                size: data.len() as u64,
                version: version.clone(),
            })
            .await;
        match recorded {
            Ok(()) => {
                if new_file && let Some(old) = previous {
                    self.thumbs.remove(library, key, &old).await;
                }
                Ok(())
            }
            Err(error) => {
                // No record describes it: it would stay forever. The previous record
                // still describes the previous file.
                if new_file {
                    self.thumbs.remove(library, key, &version).await;
                }
                Err(error)
            }
        }
    }

    /// Removes the least recently used thumbnails past the size limit.
    async fn evict_thumbs(&self) -> Result<()> {
        let over = self.store.thumbs_over(self.options.thumbs_limit).await?;
        for record in over {
            let _publishing = (self.thumbs.publish_lock(&record.library, &record.media))
                .lock()
                .await;
            // Published again meanwhile: another version, with its own file, kept.
            let current = (self.store)
                .thumbs(&record.library, vec![record.media.clone()], false)
                .await?;
            if current.first().map(|current| &current.version) != Some(&record.version) {
                continue;
            }
            (self.thumbs)
                .remove(&record.library, &record.media, &record.version)
                .await;
            self.store
                .remove_thumbs(&record.library, vec![record.media])
                .await?;
        }
        Ok(())
    }

    /// A cached thumbnail encrypted in the first version, with its media: to check a
    /// passphrase offline.
    pub(super) async fn cached_sample(&self, library: &str) -> Result<Option<(Media, Vec<u8>)>> {
        let query = MediaQuery {
            limit: Some(50),
            ..Default::default()
        };
        for media in self.store.medias(library, query, 0).await? {
            let media = media.item;
            if media.iv.is_none() || media.record.is_some() {
                continue;
            }
            if let Some(data) =
                (self.cached_bytes(library, &media.id, &thumb_version(&media))).await?
            {
                return Ok(Some((media, data)));
            }
        }
        Ok(None)
    }
}
