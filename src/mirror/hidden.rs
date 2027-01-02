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
                    origin: record::origin(&found),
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
        loop {
            let (keys, cell) = {
                let mut state = self.lock();
                let keys = state.keys.get(library).and_then(|keys| keys.get().ok());
                let Some(keys) = keys.filter(|keys| keys.ring().is_some()) else {
                    return Ok(None);
                };
                let cell: HiddenCell = state.hidden.entry(library.to_owned()).or_default().clone();
                (keys, cell)
            };
            let mut held = cell.lock().await;
            let count = self.write_count(library, &[SyncKind::Medias]);
            let mut places = None;
            if held.read_at != Some(count) {
                let records = self.store.media_records(library).await?;
                let before = held.clone();
                let mut read = off_thread(move || Hidden::read(&keys, records, &before)).await?;
                read.read_at = Some(count);
                places = Some(read.places());
                *held = Arc::new(read);
            }
            // Locked meanwhile, nothing read of it is kept. Under the lock
            // `forget_hidden` takes: never given to the store after it.
            let state = self.lock();
            let unlocked = state.keys.get(library).is_some_and(|keys| keys.is_set());
            let current = state.hidden.get(library);
            if unlocked && current.is_some_and(|current| Arc::ptr_eq(current, &cell)) {
                if let Some(places) = places {
                    self.store.set_hidden_places(library, places);
                }
                return Ok(Some(held.clone()));
            }
        }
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
        let mut state = self.lock();
        state.hidden.remove(library);
        self.store.set_hidden_places(library, Vec::new());
    }
}
