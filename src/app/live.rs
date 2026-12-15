//! Live TV as a TV app shows it: the channels of a server's live TV libraries
//! (`LibraryType::Iptv`), from the copy. A library's group choices
//! ([`ServerCopy::live_groups`]: every channel, then its groups), the channels of one
//! ([`ServerCopy::live_channels`]: numbered first, each with its streams' qualities
//! best first and its logo), and the stream a channel plays for the quality the viewer
//! prefers ([`default_quality`]). Port of the TV app's `src/live` (`channels.ts`,
//! `load.ts`) and `packages/core/src/db/channel-queries.ts`.
//!
//! A channel's groups are the library's tags: the server makes one per playlist
//! `group-title` (`generated`), and the user may add their own. Read them again when a
//! [`super::Change`] of the library comes.

use std::cmp::Ordering;
use std::collections::HashMap;

use crate::error::Result;
use crate::mirror::ItemImage;
use crate::types::channel::Channel;
use crate::types::library::LibraryType;

use super::ServerCopy;

/// What the choice of every channel of a library is called.
pub const ALL_CHANNELS: &str = "All channels";

/// A choice in a library's group list: a group, or every channel (`group` `None`).
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct LiveGroup {
    pub library: String,
    /// The tag's id; `None` for every channel of the library.
    pub group: Option<String>,
    pub name: String,
    /// Its channels.
    pub count: u32,
}

/// A channel of a live TV library, as a list shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct LiveChannel {
    pub library: String,
    pub id: String,
    pub name: String,
    pub number: Option<i32>,
    /// The qualities of its streams (`FHD`, `HD`...), best first (see
    /// [`sort_qualities`]); empty when it names none (one stream).
    pub qualities: Vec<String>,
    /// Its logo, for [`crate::Mirror::artwork`] or [`crate::Mirror::artwork_file`] (a
    /// poster). The server has none for a channel without one: a monogram stands in.
    pub logo: ItemImage,
}

impl LiveChannel {
    fn new(library: &str, channel: &Channel) -> LiveChannel {
        let mut qualities: Vec<String> = (channel.variants.iter().flatten())
            .filter_map(|variant| variant.quality.clone())
            .filter(|quality| !quality.is_empty())
            .collect();
        qualities.sort();
        qualities.dedup();
        LiveChannel {
            library: library.to_owned(),
            id: channel.id.clone(),
            name: channel.name.clone(),
            number: channel.channel_number,
            qualities: sort_qualities(qualities),
            logo: ItemImage::from(channel),
        }
    }
}

/// The quality levels, best first: `UHD` is `4K`.
const QUALITY_LEVELS: [&str; 5] = ["4K", "FHD", "HD", "SD", "LOW"];
const UNKNOWN_LEVEL: usize = QUALITY_LEVELS.len();

/// Where a stream's quality stands, 0 being the best: `FHD BKP` is at the `FHD` level.
fn quality_level(quality: &str) -> usize {
    let name = (quality.trim().split(' ').next())
        .unwrap_or_default()
        .to_uppercase();
    let name = if name == "UHD" { "4K".to_owned() } else { name };
    (QUALITY_LEVELS.iter())
        .position(|level| *level == name)
        .unwrap_or(UNKNOWN_LEVEL)
}

/// Qualities best first, a level's main stream before its backups (a name of two
/// words, `FHD BKP`); names of no known level last, in their order.
pub fn sort_qualities(mut qualities: Vec<String>) -> Vec<String> {
    let rank =
        |quality: &str| quality_level(quality) * 2 + usize::from(quality.trim().contains(' '));
    qualities.sort_by_key(|quality| rank(quality));
    qualities
}

/// The stream a channel plays at first, of its `qualities`: the best one that does not
/// exceed `preferred` (a quality name, `4K`, `FHD`, `HD` or `SD`; another is read as
/// the best), else the closest above it. `None` when the channel names no quality (the
/// server then plays its only stream).
pub fn default_quality(qualities: &[String], preferred: &str) -> Option<String> {
    let sorted = sort_qualities(qualities.to_vec());
    let limit = match quality_level(preferred) {
        UNKNOWN_LEVEL => 0,
        level => level,
    };
    let known: Vec<&String> = (sorted.iter())
        .filter(|quality| quality_level(quality) < UNKNOWN_LEVEL)
        .collect();
    // Best first: the first at or under the limit, else the main stream of the
    // closest level above it (the worst there is: all are above).
    let closest = known.iter().map(|quality| quality_level(quality)).max();
    (known.iter().find(|quality| quality_level(quality) >= limit))
        .or_else(|| (known.iter()).find(|quality| Some(quality_level(quality)) == closest))
        .map(|quality| (*quality).clone())
        .or_else(|| sorted.first().cloned())
}

/// Numbered channels first, in their order; the others by name.
fn channel_order(a: &Channel, b: &Channel) -> Ordering {
    let number = |c: &Channel| (c.channel_number.is_none(), c.channel_number);
    (number(a).cmp(&number(b)))
        .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        .then_with(|| a.id.cmp(&b.id))
}

impl ServerCopy {
    /// A live TV library's group choices: every channel first, then the groups that
    /// have channels, the user's own before the playlist's, by name. Empty for another
    /// kind of library.
    pub async fn live_groups(&self, library: &str) -> Result<Vec<LiveGroup>> {
        if !self.is_live(library).await? {
            return Ok(Vec::new());
        }
        let channels = self.mirror().channels(library).await?;
        let mut counts: HashMap<&str, u32> = HashMap::new();
        for tag in channels.iter().flat_map(|c| c.tags.iter().flatten()) {
            *counts.entry(tag.as_str()).or_default() += 1;
        }
        let mut tags: Vec<_> = (self.tags(library).await?.into_iter())
            .filter_map(|tag| Some((counts.get(tag.id.as_str()).copied()?, tag)))
            .collect();
        tags.sort_by(|(_, a), (_, b)| {
            (a.generated.cmp(&b.generated))
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
                .then_with(|| a.id.cmp(&b.id))
        });
        let all = LiveGroup {
            library: library.to_owned(),
            group: None,
            name: ALL_CHANNELS.to_owned(),
            count: u32::try_from(channels.len()).unwrap_or(u32::MAX),
        };
        let groups = tags.into_iter().map(|(count, tag)| LiveGroup {
            library: library.to_owned(),
            group: Some(tag.id),
            name: tag.name,
            count,
        });
        Ok(std::iter::once(all).chain(groups).collect())
    }

    /// The channels of a live TV library, of one group when `group` is given:
    /// numbered first, in their order, the others by name. Empty for another kind of
    /// library.
    pub async fn live_channels(
        &self,
        library: &str,
        group: Option<&str>,
    ) -> Result<Vec<LiveChannel>> {
        if !self.is_live(library).await? {
            return Ok(Vec::new());
        }
        let mut channels = self.mirror().channels(library).await?;
        if let Some(group) = group {
            channels.retain(|c| c.tags.iter().flatten().any(|tag| tag == group));
        }
        channels.sort_by(channel_order);
        Ok((channels.iter())
            .map(|channel| LiveChannel::new(library, channel))
            .collect())
    }

    async fn is_live(&self, library: &str) -> Result<bool> {
        let kind = self.mirror().library(library).await?.map(|l| l.kind);
        Ok(kind == Some(LibraryType::Iptv))
    }
}

#[cfg(test)]
mod tests;
