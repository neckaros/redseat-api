//! What the user watched and where they stopped: the per-user fields of movies and
//! episodes (`watched`, `progress`, `progress_modified`).
//!
//! The server keeps them per user, and changing them does not change an item's
//! `modified`: a sync from a watermark never brings them again. So a screen that shows
//! them reads them again from the server when it opens ([`Mirror::refresh_viewing`]),
//! and what this app changes is written to the copy at once.

use super::store::{Changes, FileLinks, SyncKind};
use super::sync::{PAGE_OVERLAP, fetch_page};
use super::{Mirror, PAGE_SIZE, not_connected};
use crate::client::now_ms;
use crate::error::Result;
use crate::library::LibraryApi;
use crate::types::episode::Episode;
use crate::types::library::LibraryType;

/// Pages read at most by [`Mirror::refresh_viewing`]: a server that ignores `offset`
/// would otherwise be read forever.
const MAX_PAGES: usize = 1000;

impl Mirror {
    /// What the medias of a library are the files of: which movies and episodes can
    /// be played.
    pub async fn file_links(&self, library: &str) -> Result<FileLinks> {
        self.inner.store.file_links(library).await
    }

    /// Reads the movies of a movies library, or the episodes of a shows library, again
    /// from the server, and writes those whose per-user fields changed (watched on
    /// another device, a new resume position): they come as a change of the library,
    /// like a sync's. Nothing for other libraries. Needs the server.
    pub async fn refresh_viewing(&self, library: &str) -> Result<()> {
        let kind = match self.inner.library(library).map(|l| l.kind) {
            Some(LibraryType::Movies) => SyncKind::Movies,
            Some(LibraryType::Shows) => SyncKind::Episodes,
            _ => return Ok(()),
        };
        let api = self.inner.api(library).ok_or_else(not_connected)?;
        let generation = self.generation(library).await?;
        let mut offset: u32 = 0;
        let mut first: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let page = fetch_page(&api, kind, None, offset).await?;
            // A server that ignores `offset` sends the first page again.
            if offset > 0 && page.ids.first() == first.as_ref() {
                break;
            }
            first = first.or_else(|| page.ids.first().cloned());
            let len = page.len;
            // Only what differs is written and told: the same item is left alone.
            self.inner.write(library, generation, page.changes).await?;
            if len < PAGE_SIZE as usize {
                break;
            }
            offset += len as u32 - PAGE_OVERLAP;
        }
        Ok(())
    }

    /// Marks a movie watched now, or not watched, on the server then in the copy.
    pub async fn set_movie_watched(&self, library: &str, movie: &str, watched: bool) -> Result<()> {
        let date = watched.then(now_ms);
        self.connected(library)?
            .set_movie_watched(movie, date.unwrap_or(0))
            .await?;
        if let Some(mut stored) = self.movie(library, movie).await? {
            stored.item.watched = date;
            self.write_one(library, Changes::movie(stored)).await?;
        }
        Ok(())
    }

    /// Saves where the user stopped in a movie (milliseconds), on the server then in
    /// the copy.
    pub async fn set_movie_progress(
        &self,
        library: &str,
        movie: &str,
        progress: u64,
    ) -> Result<()> {
        self.connected(library)?
            .set_movie_progress(movie, progress)
            .await?;
        if let Some(mut stored) = self.movie(library, movie).await? {
            stored.item.progress = Some(progress);
            stored.item.progress_modified = Some(now_ms().max(0) as u64);
            self.write_one(library, Changes::movie(stored)).await?;
        }
        Ok(())
    }

    /// Marks an episode watched now, or not watched, on the server then in the copy.
    pub async fn set_episode_watched(
        &self,
        library: &str,
        episode: &Episode,
        watched: bool,
    ) -> Result<()> {
        let date = watched.then(now_ms);
        let Episode {
            serie,
            season,
            number,
            ..
        } = episode;
        self.connected(library)?
            .set_episode_watched(serie, *season, *number, date.unwrap_or(0))
            .await?;
        if let Some(mut stored) = self.episode(library, &episode.id()).await? {
            stored.watched = date;
            self.write_one(library, Changes::episode(stored)).await?;
        }
        Ok(())
    }

    /// Saves where the user stopped in an episode (milliseconds), on the server then
    /// in the copy.
    pub async fn set_episode_progress(
        &self,
        library: &str,
        episode: &Episode,
        progress: u64,
    ) -> Result<()> {
        let Episode {
            serie,
            season,
            number,
            ..
        } = episode;
        self.connected(library)?
            .set_episode_progress(serie, *season, *number, progress)
            .await?;
        if let Some(mut stored) = self.episode(library, &episode.id()).await? {
            stored.progress = Some(progress);
            stored.progress_modified = Some(now_ms().max(0) as u64);
            self.write_one(library, Changes::episode(stored)).await?;
        }
        Ok(())
    }

    /// The library's connection, or the error saying there is none.
    fn connected(&self, library: &str) -> Result<LibraryApi> {
        self.inner.api(library).ok_or_else(not_connected)
    }

    /// The generation the library's rows are stamped with: a full sync running now
    /// keeps what is written with it.
    async fn generation(&self, library: &str) -> Result<i64> {
        let state = self.inner.store.sync_state(library).await?;
        Ok(state.map_or(0, |state| state.generation))
    }

    async fn write_one(&self, library: &str, changes: Changes) -> Result<()> {
        let generation = self.generation(library).await?;
        self.inner.write(library, generation, changes).await
    }
}
