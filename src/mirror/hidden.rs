//! What the copy finds of medias by their records: where they were taken (the map, the
//! area filter) and the photos of a device they were sent from. In an encrypted library
//! with a keyring, neither the server nor the store can read them ([`crate::record`]):
//! while it is unlocked, they are read here, kept in memory, and forgotten once it is
//! locked.

use std::collections::HashMap;
use std::sync::Arc;

#[cfg(all(feature = "app", not(target_arch = "wasm32")))]
use rs_plugin_common_interfaces::url::RsLink;

#[cfg(all(feature = "app", not(target_arch = "wasm32")))]
use super::photos::MediaOrigin;
use super::store::HiddenPlace;
use super::{Inner, SyncKind};
use crate::error::Result;
use crate::library_keys::{LibraryKeys, off_thread};
use crate::record;
use crate::types::media::MediaQuery;

/// What the records of a library say.
#[derive(Default)]
pub(super) struct Hidden {
    /// The copy's count of writes of medias it was read at.
    read_at: Option<u64>,
    medias: HashMap<String, Found>,
}

/// What the record of a media says. One that can't be read is left out.
#[derive(Clone)]
struct Found {
    /// The record itself, encrypted: another one is read again.
    record: Arc<str>,
    place: Option<(f64, f64)>,
    #[cfg(all(feature = "app", not(target_arch = "wasm32")))]
    origin: Option<RsLink>,
}

/// Where the hidden infos of a library are, one reading at a time.
pub(super) type HiddenCell = Arc<tokio::sync::Mutex<Arc<Hidden>>>;

impl Hidden {
    /// Reads `records` (by media), but those read `before`.
    fn read(keys: &LibraryKeys, records: Vec<(String, String)>, before: &Hidden) -> Self {
        let medias = (records.into_iter())
            .filter_map(|(media, record)| {
                let known = before.medias.get(&media);
                if let Some(known) = known.filter(|known| *known.record == *record) {
                    return Some((media, known.clone()));
                }
                let found = record::open(keys, &media, &record).ok()?;
                let degrees = |name: &str| found.get(name).and_then(|value| value.as_f64());
                let found = Found {
                    place: degrees("lat").zip(degrees("long")),
                    #[cfg(all(feature = "app", not(target_arch = "wasm32")))]
                    origin: (found.get("origin"))
                        .and_then(|origin| serde_json::from_value(origin.clone()).ok()),
                    record: record.into(),
                };
                Some((media, found))
            })
            .collect();
        Hidden {
            read_at: None,
            medias,
        }
    }

    fn places(&self) -> Vec<HiddenPlace> {
        let places = self.medias.iter().filter_map(|(media, found)| {
            let (lat, long) = found.place?;
            Some(HiddenPlace {
                media: media.clone(),
                lat,
                long,
            })
        });
        places.collect()
    }

    /// The medias sent from the photo `id` of a device.
    #[cfg(all(feature = "app", not(target_arch = "wasm32")))]
    pub(super) fn medias_of_origin(&self, id: &str) -> Vec<MediaOrigin> {
        (self.medias.iter())
            .filter_map(|(media, found)| {
                let origin = found.origin.as_ref().filter(|origin| origin.id == id)?;
                Some(MediaOrigin::of(media.clone(), origin))
            })
            .collect()
    }
}

impl Inner {
    /// What the records of `library` say now, its places given to the store; `None` for a
    /// library without a keyring, or locked.
    pub(super) async fn hidden(&self, library: &str) -> Result<Option<Arc<Hidden>>> {
        let keys = self.keys_of(library).filter(|keys| keys.ring().is_some());
        let Some(keys) = keys else {
            return Ok(None);
        };
        let cell: HiddenCell = (self.lock().hidden)
            .entry(library.to_owned())
            .or_default()
            .clone();
        let mut held = cell.lock().await;
        let count = self.write_count(library, &[SyncKind::Medias]);
        if held.read_at != Some(count) {
            let records = self.store.media_records(library).await?;
            let before = held.clone();
            let mut read = off_thread(move || Hidden::read(&keys, records, &before)).await?;
            read.read_at = Some(count);
            self.store.set_hidden_places(library, read.places());
            *held = Arc::new(read);
        }
        // Locked meanwhile: nothing read of it stays.
        if self.keys_of(library).is_none() {
            self.forget_hidden(library);
            return Ok(None);
        }
        Ok(Some(held.clone()))
    }

    /// Before a read of the store with `query`: when it asks an area, the store is given
    /// the places the records of the library say.
    pub(super) async fn place_hidden(&self, library: &str, query: &MediaQuery) -> Result<()> {
        if !query.gps_square.is_empty() {
            self.hidden(library).await?;
        }
        Ok(())
    }

    /// Forgets what the records of a library locked or gone said.
    pub(super) fn forget_hidden(&self, library: &str) {
        self.lock().hidden.remove(library);
        self.store.set_hidden_places(library, Vec::new());
    }
}
