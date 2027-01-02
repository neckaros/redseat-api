//! What a video player needs of a movie or an episode, like the Redseat TV app's
//! player: its files as a player reads them ([`PlayFile`]), where a file streams from
//! ([`ServerCopy::stream_url`]), what the user watched of it ([`Playback`]) and the
//! episode that comes after ([`episode_after`]).
//!
//! The audio and subtitle tracks are [`super::tracks`]'; the page a title opens on,
//! what Play plays and what the user watched are [`super::catalog`]'s.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};

use super::ServerCopy;
use super::catalog::{EpisodeRow, Playable, ShowPage, WATCHED_AT};
use crate::error::{Error, Result};
use crate::library::{MediaItem, is_media_encrypted};

/// A video file as a player reads it: which engine plays it, the display's refresh
/// rate, its HDR and technical line, and its Version label. A summary, never the whole
/// media: read that from the copy by its id when needed ([`ServerCopy::media`]).
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct PlayFile {
    /// The media's id.
    pub id: String,
    /// Its name.
    pub name: String,
    /// Its MIME type, "video/x-matroska".
    pub mimetype: String,
    /// In bytes.
    pub size: Option<u64>,
    /// In seconds.
    pub duration: Option<u64>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// Frames per second, "23.976".
    pub fps: Option<f64>,
    /// As the server read it, "bt2020nc".
    pub color_space: Option<String>,
    /// Video codecs, in stream order (ffprobe's names: "hevc").
    pub vcodecs: Vec<String>,
    /// Audio codecs, in stream order ("eac3").
    pub acodecs: Vec<String>,
    /// Each audio stream's channels, in stream order.
    pub achan: Vec<u32>,
    /// Encrypted: the media's own (an IV) or its library's. A player that streams
    /// cannot read it.
    pub encrypted: bool,
    /// What it plays: the movie, or the episodes from the one asked to the last it
    /// covers (a file of several episodes). Each is watched when it ends, and the next
    /// episode comes after the last ([`ServerCopy::episode_after`]).
    pub covers: Vec<Playable>,
}

impl PlayFile {
    /// `media`, a file of `target`, in a library encrypted (`crypt`) or not.
    pub fn new(media: &MediaItem, target: &Playable, crypt: bool) -> PlayFile {
        let item = &media.item;
        PlayFile {
            id: item.id.clone(),
            name: item.name.clone(),
            mimetype: item.mimetype.clone(),
            size: item.size,
            duration: item.duration.map(|d| d as u64),
            width: item.width.map(|w| w as u32),
            height: item.height.map(|h| h as u32),
            fps: item.fps,
            color_space: item.color_space.clone(),
            vcodecs: item.vcodecs.clone().unwrap_or_default(),
            acodecs: item.acodecs.clone().unwrap_or_default(),
            achan: (item.achan.iter().flatten()).map(|c| *c as u32).collect(),
            encrypted: crypt || is_media_encrypted(item),
            covers: covers(media, target),
        }
    }
}

/// What `media` plays of `target`: the movie, or the episode and those after it the
/// file covers in its season (its link's `episode_to`).
fn covers(media: &MediaItem, target: &Playable) -> Vec<Playable> {
    let Playable::Episode {
        serie,
        season,
        number,
    } = target
    else {
        return vec![target.clone()];
    };
    let series = (media.relations.as_ref()).and_then(|r| r.series.as_ref());
    let last = (series.into_iter().flatten())
        .filter(|link| link.id == *serie && link.season == Some(*season))
        .filter_map(|link| {
            let first = link.episode?;
            let last = link.episode_to.unwrap_or(first).max(first);
            (first..=last).contains(number).then_some(last)
        })
        .max()
        .unwrap_or(*number);
    (*number..=last)
        .map(|number| Playable::Episode {
            serie: serie.clone(),
            season: *season,
            number,
        })
        .collect()
}

/// The episode with a file after episode `number` of `season`: the next one in the
/// regular seasons, or in the specials (season 0) while a special plays. Never from
/// the regular seasons into the specials, nor back. After a file of several episodes,
/// give the last it covers ([`PlayFile::covers`]).
pub fn episode_after<'a>(
    episodes: impl IntoIterator<Item = &'a EpisodeRow>,
    season: u32,
    number: u32,
) -> Option<&'a EpisodeRow> {
    let specials = season == 0;
    (episodes.into_iter())
        .filter(|row| row.available && (row.episode.season == 0) == specials)
        .filter(|row| (row.episode.season, row.episode.number) > (season, number))
        .min_by_key(|row| (row.episode.season, row.episode.number))
}

/// A movie or an episode playing: saves what the user watched of it as the player
/// reports where its file is ([`Self::report`]). Before [`WATCHED_AT`] of the file,
/// the resume position; past it, every title the file covers is marked watched (a
/// file of several episodes marks each), once: the next reports past the end of the
/// files marked change nothing until one comes before the end (a rewind, or another
/// of its files), as a player reports every few seconds. Clones share that state (a
/// picture-in-picture window). Offline too: the copy's action queue sends it once
/// reached.
#[derive(Clone)]
pub struct Playback {
    copy: ServerCopy,
    library: String,
    target: Playable,
    /// Media id → what its file covers ([`PlayFile::covers`]).
    covers: HashMap<String, Vec<Playable>>,
    /// The files marked watched (or being marked), until a report before the end (of
    /// any file: they all save `target`'s position).
    watched: Arc<Mutex<HashSet<String>>>,
}

impl Playback {
    /// `target` of `library`, played from `files` (its files as
    /// [`ServerCopy::play_files`] reads them; none for a file never in the copy, such as
    /// a source played from its address: it covers `target` alone).
    pub fn new(
        copy: ServerCopy,
        library: impl Into<String>,
        target: Playable,
        files: &[PlayFile],
    ) -> Playback {
        let covers = (files.iter())
            .map(|file| (file.id.clone(), file.covers.clone()))
            .collect();
        Playback {
            copy,
            library: library.into(),
            target,
            covers,
            watched: Arc::default(),
        }
    }

    /// The movie or the episode asked.
    pub fn target(&self) -> &Playable {
        &self.target
    }

    /// What the file `media` covers: the titles it marks watched.
    pub fn covers(&self, media: &str) -> Vec<Playable> {
        (self.covers.get(media).cloned()).unwrap_or_else(|| vec![self.target.clone()])
    }

    /// Saves where the file `media` is, `position` of `duration` in milliseconds:
    /// the resume position, or what it covers watched (see [`Playback`]). Whether this
    /// report marked it watched.
    pub async fn report(&self, media: &str, position: u64, duration: u64) -> Result<bool> {
        if !is_watched_at(position, duration) {
            self.marks().clear();
            let (library, target) = (&self.library, &self.target);
            self.copy.save_progress(library, target, position).await?;
            return Ok(false);
        }
        if !self.marks().insert(media.to_owned()) {
            return Ok(false);
        }
        // Released unless every title is marked: a failure, or a report dropped
        // midway, lets the next report try again.
        let mut mark = Mark {
            playback: self,
            media,
            done: false,
        };
        for title in self.covers(media) {
            self.copy.set_watched(&self.library, &title, true).await?;
        }
        mark.done = true;
        Ok(true)
    }

    fn marks(&self) -> std::sync::MutexGuard<'_, HashSet<String>> {
        self.watched.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A file being marked watched by [`Playback::report`]: forgotten when dropped before
/// `done`.
struct Mark<'a> {
    playback: &'a Playback,
    media: &'a str,
    done: bool,
}

impl Drop for Mark<'_> {
    fn drop(&mut self) {
        if !self.done {
            self.playback.marks().remove(self.media);
        }
    }
}

/// Whether `position` of `duration` (in the same unit) marks a video watched: past
/// [`WATCHED_AT`] of a known length ([`ServerCopy::record_playback`]'s rule).
pub fn is_watched_at(position: u64, duration: u64) -> bool {
    duration > 0 && position as f64 >= duration as f64 * WATCHED_AT
}

impl ShowPage {
    /// The episode with a file after episode `number` of `season` ([`episode_after`]).
    pub fn episode_after(&self, season: u32, number: u32) -> Option<&EpisodeRow> {
        let rows = (self.seasons.iter()).flat_map(|season| &season.episodes);
        episode_after(rows, season, number)
    }
}

impl ServerCopy {
    /// The video files of a movie or an episode as a player reads them, from the copy,
    /// in [`Self::files`]' order: the first one is what Play plays, the others are its
    /// versions.
    pub async fn play_files(&self, library: &str, target: &Playable) -> Result<Vec<PlayFile>> {
        let crypt = (self.mirror().library(library).await?).is_some_and(|l| l.crypt == Some(true));
        let files = self.files(library, target).await?;
        Ok((files.iter())
            .map(|media| PlayFile::new(media, target, crypt))
            .collect())
    }

    /// Playing `target` from its files ([`Self::play_files`]): what the user watched
    /// of it is saved as the player reports ([`Playback`]).
    pub async fn playback(&self, library: &str, target: &Playable) -> Result<Playback> {
        let files = self.play_files(library, target).await?;
        Ok(Playback::new(self.clone(), library, target.clone(), &files))
    }

    /// The episode with a file that plays after `playing`, from the copy: its row on
    /// the show's page, with its Play (where it resumes). After a file of several
    /// episodes, give the last it covers ([`PlayFile::covers`]). `None` after the last
    /// one, for a movie, and when the copy does not have the show ([`episode_after`]).
    pub async fn episode_after(
        &self,
        library: &str,
        playing: &Playable,
    ) -> Result<Option<EpisodeRow>> {
        let Playable::Episode {
            serie,
            season,
            number,
        } = playing
        else {
            return Ok(None);
        };
        let page = self.show_page(library, serie).await?;
        Ok(page.and_then(|page| page.episode_after(*season, *number).cloned()))
    }

    /// The URL a player streams a media's file from, without the user's token: it
    /// carries its own, good for 6 hours ([`LibraryApi::media_share_url`](crate::LibraryApi::media_share_url)).
    /// Needs the server. The bytes are as stored: an encrypted file
    /// ([`PlayFile::encrypted`]) does not play from it. At the address the copy is
    /// connected to: good for a cast device next to this one too, which reaches it as
    /// this device does, at home without a public address; to send to someone, use
    /// [`Self::share_url`].
    pub async fn stream_url(&self, library: &str, media: &str) -> Result<String> {
        let api = (self.mirror().library_api(library)).ok_or_else(|| Error::Network {
            message: "Connect to the server to play this file.".to_owned(),
            path: None,
        })?;
        api.media_share_url(media).await
    }

    /// A URL of a media's file to send to someone: it opens anywhere, for 6 hours
    /// ([`LibraryApi::media_public_url`](crate::LibraryApi::media_public_url)).
    /// [`Error::NoPublicAddress`] says why there is none; refused in an encrypted
    /// library. Needs the server.
    pub async fn share_url(&self, library: &str, media: &str) -> Result<String> {
        let api = (self.mirror().library_api(library)).ok_or_else(|| Error::Network {
            message: "Connect to the server to share this file.".to_owned(),
            path: None,
        })?;
        api.media_public_url(media).await
    }
}

#[cfg(test)]
mod tests;
