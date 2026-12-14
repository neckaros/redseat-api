//! What a video player needs of a movie or an episode, like the Redseat TV app's
//! player: its files as a player reads them ([`PlayFile`]), where a file streams from
//! ([`ServerCopy::stream_url`]) and the episode that comes after ([`episode_after`]).
//!
//! The audio and subtitle tracks are [`super::tracks`]'; the page a title opens on,
//! what Play plays and what the user watched are [`super::catalog`]'s.

use super::ServerCopy;
use super::catalog::{EpisodeRow, Playable, ShowPage};
use crate::error::{Error, Result};
use crate::library::MediaItem;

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
            encrypted: crypt || item.iv.is_some(),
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
    /// ([`PlayFile::encrypted`]) does not play from it.
    pub async fn stream_url(&self, library: &str, media: &str) -> Result<String> {
        let api = (self.mirror().library_api(library)).ok_or_else(|| Error::Network {
            message: "Connect to the server to play this file.".to_owned(),
            path: None,
        })?;
        api.media_share_url(media).await
    }
}

#[cfg(test)]
mod tests;
