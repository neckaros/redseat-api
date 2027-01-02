//! The keys of the encrypted libraries (`crypt`) of a mirror: unlocking one, and its
//! keyring, in the second version of the format ([`crate::crypto::v2`]).
//!
//! - **Unlocking** ([`Mirror::set_passphrase`], [`Mirror::unlock_with_recovery_key`]):
//!   with a keyring, its passphrase opens it, offline too. What the copy remembers of it
//!   ([`MirrorStore::known_keyring`](super::MirrorStore::known_keyring)) has an older one
//!   refused, and so the first version once the library has left it.
//! - **Following it** (`follow_keyring`): another device may change it while the library is
//!   unlocked here. Its current key opens the new one too, so nothing is asked. A library
//!   that gets its first keyring, or another key, is locked: its new passphrase is asked.
//! - **Changing it**: [`Mirror::create_keyring`], [`Mirror::change_passphrase`],
//!   [`Mirror::confirm_library`]. By an admin, connected.

use std::sync::Arc;

use redseat_crypto::v2::{self, Keyring, KnownKeyring, MasterKeys, OpenKeyring, V1Keys};

use super::{Inner, Mirror, MirrorEvent, not_connected};
use crate::error::{Error, Result};
use crate::library::{LibraryApi, check_passphrase};
use crate::library_keys::{
    KeyCell, LibraryKeys, check_known, keyring_text, off_thread, open_keyring, parse_keyring,
};
use crate::texts::{Texts, Visitor, is_first_version_text};
use crate::types::library::ServerLibraryForRead;
use crate::types::media::{Media, MediaQuery};
use crate::types::person::PeopleQuery;
use crate::types::tag::TagQuery;

/// Where an encrypted library is with its keyring ([`Mirror::keyring_state`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct KeyringState {
    /// It has one: it is in the second version of the format. Without one, an admin makes
    /// it ([`Mirror::create_keyring`]).
    pub created: bool,
    /// Its keys are here: it can be read.
    pub unlocked: bool,
    /// Unlocked, but it was restored from a backup: nothing is written in it until an
    /// admin confirms it ([`Mirror::confirm_library`]).
    pub to_confirm: bool,
    /// Unlocked, and something in it may still be in the first version.
    pub first_version: bool,
}

/// What is known of a library with a keyring, locked or not ([`Inner::keyring_kept`]).
pub(super) struct KeyringKept {
    /// Something in it may still be in the first version.
    pub(super) first_version: bool,
}

/// A library whose keyring this device is changing: what the server tells of it
/// meanwhile is not followed, or only once this failed ([`Inner::changing_keyring`]).
struct Changing<'a> {
    inner: &'a Inner,
    library: &'a str,
}

impl<'a> Changing<'a> {
    fn begin(inner: &'a Inner, library: &'a str) -> Result<Self> {
        if !(inner.lock().changing_keyrings).insert(library.to_owned()) {
            return Err(Error::transport(
                "the keys of this library are being changed",
            ));
        }
        Ok(Changing { inner, library })
    }
}

impl Drop for Changing<'_> {
    fn drop(&mut self) {
        self.inner.lock().changing_keyrings.remove(self.library);
    }
}

impl Mirror {
    /// Sets the passphrase of an encrypted library: [`Error::InvalidPassphrase`] when it is
    /// a wrong one, [`Error::PassphraseRequired`] when it was forgotten during its check
    /// ([`Self::forget_passphrase`]).
    ///
    /// With a keyring, it opens it, offline too. Without one, it is checked on a cached
    /// thumbnail, or else with the server when connected; offline without a cached
    /// thumbnail it is kept unchecked.
    pub async fn set_passphrase(&self, library: &str, passphrase: &str) -> Result<()> {
        let inner = &self.inner;
        let cell = inner.lock().keys_of(library);
        let forgotten = cell.times_forgotten();
        let keys = match inner.keyring(library)? {
            Some(keyring) => {
                let ring = open_keyring(keyring, passphrase).await?;
                inner.remember_keyring(library, &ring).await?;
                LibraryKeys::of_keyring(library, ring)
            }
            None => {
                // Once it had a keyring, it never goes back to the first version.
                if inner.store.known_keyring(library).await?.is_some() {
                    return Err(v2::Error::Rollback.into());
                }
                let keys = LibraryKeys::of_passphrase(library, passphrase);
                if let Some(first) = keys.v1() {
                    match inner.cached_sample(library).await? {
                        Some((media, data)) => check_passphrase(&first.file, &media, &data)?,
                        None => {
                            if let Some(api) = inner.api(library) {
                                api.check_key(first.file).await?;
                            }
                        }
                    }
                }
                keys
            }
        };
        self.unlocked(library, &cell, keys, forgotten).await
    }

    /// Unlocks an encrypted library with the recovery key of its keyring
    /// ([`Self::recovery_key`]), when its passphrase is lost: a new one is then to choose
    /// ([`Self::change_passphrase`]).
    pub async fn unlock_with_recovery_key(&self, library: &str, recovery_key: &str) -> Result<()> {
        let inner = &self.inner;
        let cell = inner.lock().keys_of(library);
        let forgotten = cell.times_forgotten();
        let keyring = (inner.keyring(library)?).ok_or(v2::Error::NotEncryptedV2)?;
        let ring = keyring.open_with_recovery_key(recovery_key)?;
        inner.remember_keyring(library, &ring).await?;
        let keys = LibraryKeys::of_keyring(library, ring);
        self.unlocked(library, &cell, keys, forgotten).await
    }

    async fn unlocked(
        &self,
        library: &str,
        cell: &KeyCell,
        keys: LibraryKeys,
        forgotten: u64,
    ) -> Result<()> {
        cell.set(keys, forgotten)?;
        // Its keyring may have changed during the check.
        self.inner.follow_keyring(library).await?;
        if !cell.is_set() {
            return Err(Error::PassphraseRequired);
        }
        self.inner.emit(MirrorEvent::Unlocked {
            library: library.to_owned(),
        });
        // Its actions wait for the keys: their names are encrypted when sent.
        self.inner.replay();
        Ok(())
    }

    /// Takes out of an answer of the server what should be encrypted and is not
    /// ([`Texts::clean`]), as the copy does of what it keeps.
    #[cfg(feature = "epub")]
    pub(crate) fn clean_answer(&self, library: &str, answer: &mut impl Texts) {
        if let Some(kept) = self.inner.keyring_kept(library) {
            answer.clean(kept.first_version);
        }
    }

    /// Where an encrypted library is with its keyring; `None` for a library that is not
    /// encrypted, or that the copy does not have.
    pub fn keyring_state(&self, library: &str) -> Option<KeyringState> {
        (self.inner.library(library)).filter(|l| l.is_crypted())?;
        let keys = self.inner.keys_of(library);
        let keys = keys.as_ref();
        Some(KeyringState {
            created: self.inner.keyring_kept(library).is_some(),
            unlocked: keys.is_some(),
            to_confirm: keys.is_some_and(|keys| keys.writing_key().is_err()),
            first_version: keys.is_some_and(|keys| keys.v1().is_some()),
        })
    }

    /// Makes the first keyring of an encrypted library, with a new `passphrase`: from now
    /// on, everything written in it is in the second version of the format. What it has is
    /// still read, with the keys of its former passphrase, kept in the keyring: the
    /// library is to be unlocked with it first ([`Error::PassphraseRequired`]), but for an
    /// empty one. Other devices ask for the new passphrase. Needs the admin role.
    pub async fn create_keyring(&self, library: &str, passphrase: &str) -> Result<()> {
        let making = self.make_first_keyring(library, passphrase);
        self.inner.changing_keyring(library, making).await
    }

    async fn make_first_keyring(&self, library: &str, passphrase: &str) -> Result<()> {
        let inner = &self.inner;
        let api = inner.api(library).ok_or_else(not_connected)?;
        let cell = inner.lock().keys_of(library);
        let forgotten = cell.times_forgotten();
        let known = inner.store.known_keyring(library).await?.is_some();
        if known || inner.keyring(library)?.is_some() {
            return Err(Error::ChangedSinceRead {
                id: library.to_owned(),
                message: "the library has a keyring already".to_owned(),
                path: None,
            });
        }
        let first = match inner.keys_of(library) {
            Some(keys) => first_keys(&api, &keys).await?,
            None => {
                if !is_empty(&api).await? {
                    return Err(Error::PassphraseRequired);
                }
                None
            }
        };
        let (id, chosen) = (library.to_owned(), chosen(passphrase)?);
        let ring = off_thread(move || OpenKeyring::create(&id, &chosen, first)).await??;
        self.keep_keyring(&api, ring, &cell, forgotten).await
    }

    /// Changes the passphrase of an unlocked library: the other devices that have it
    /// unlocked stay so. Its keys stay the same. Needs its keyring and the admin role.
    pub async fn change_passphrase(&self, library: &str, passphrase: &str) -> Result<()> {
        self.change_keyring(library, passphrase, |ring, passphrase| {
            ring.with_passphrase(&passphrase)
        })
        .await
    }

    /// Confirms that a restored library is the one its keyring was made for, so it can be
    /// written again ([`Error::KeyringNotConfirmed`]). `passphrase` is its current one;
    /// unlocked with the recovery key, its new one. Needs the admin role.
    pub async fn confirm_library(&self, library: &str, passphrase: &str) -> Result<()> {
        let id = library.to_owned();
        self.change_keyring(library, passphrase, move |ring, passphrase| {
            ring.with_library(&id, &passphrase)
        })
        .await
    }

    /// The recovery key of an unlocked library, to keep somewhere safe: it opens the
    /// library without the passphrase ([`Self::unlock_with_recovery_key`]). Never to store
    /// or to log.
    pub fn recovery_key(&self, library: &str) -> Result<String> {
        let keys = (self.inner.keys_of(library)).ok_or(Error::PassphraseRequired)?;
        let ring = keys.ring().ok_or(v2::Error::NotEncryptedV2)?;
        Ok(ring.keys().current.recovery_key().to_string())
    }

    async fn change_keyring(
        &self,
        library: &str,
        passphrase: &str,
        change: impl FnOnce(&OpenKeyring, String) -> v2::Result<OpenKeyring> + Send + 'static,
    ) -> Result<()> {
        let making = self.make_next_keyring(library, passphrase, change);
        self.inner.changing_keyring(library, making).await
    }

    async fn make_next_keyring(
        &self,
        library: &str,
        passphrase: &str,
        change: impl FnOnce(&OpenKeyring, String) -> v2::Result<OpenKeyring> + Send + 'static,
    ) -> Result<()> {
        let inner = &self.inner;
        let api = inner.api(library).ok_or_else(not_connected)?;
        let passphrase = chosen(passphrase)?;
        let cell = inner.lock().keys_of(library);
        let forgotten = cell.times_forgotten();
        let keys = inner.keys_of(library).ok_or(Error::PassphraseRequired)?;
        let changed = off_thread(move || {
            let ring = keys.ring().ok_or(v2::Error::NotEncryptedV2)?;
            change(ring, passphrase)
        })
        .await?;
        let ring = match changed {
            Err(v2::Error::WrongPassphrase) => return Err(Error::InvalidPassphrase),
            ring => ring?,
        };
        self.keep_keyring(&api, ring, &cell, forgotten).await
    }

    /// Gives `ring` to the server, then keeps it here. The library had been locked
    /// `forgotten` times when `ring` began to be made: locked since, nothing is changed.
    async fn keep_keyring(
        &self,
        api: &LibraryApi,
        ring: OpenKeyring,
        cell: &KeyCell,
        forgotten: u64,
    ) -> Result<()> {
        let (inner, library) = (&self.inner, api.id());
        if cell.times_forgotten() != forgotten {
            return Err(Error::PassphraseRequired);
        }
        let listed = api.set_keyring(&keyring_text(ring.keyring())).await?;
        // Locked meanwhile, it stays so.
        let keys = LibraryKeys::of_keyring(library, ring.clone());
        let locked = cell.set(keys, forgotten).is_err();
        // The copy has it before the device remembers it: closed in between, the library
        // still opens.
        inner.keep_library(listed).await?;
        inner.remember_keyring(library, &ring).await?;
        if !locked {
            inner.emit(MirrorEvent::Unlocked {
                library: library.to_owned(),
            });
            inner.replay();
        }
        Ok(())
    }
}

/// A new passphrase, never an empty one.
fn chosen(passphrase: &str) -> Result<String> {
    match passphrase.trim().is_empty() {
        true => Err(Error::InvalidPassphrase),
        false => Ok(passphrase.to_owned()),
    }
}

/// The keys of the first version of a library, sure to be its own: the keyring keeps them
/// for good. [`Error::InvalidPassphrase`] when they don't open what the server has.
async fn first_keys(api: &LibraryApi, keys: &LibraryKeys) -> Result<Option<V1Keys>> {
    let Some(first) = keys.v1() else {
        return Ok(None);
    };
    api.check_key(first.file).await?;
    let mut texts = FirstTexts {
        keys,
        read: 0,
        unread: 0,
    };
    let medias = MediaQuery {
        limit: Some(100),
        ..Default::default()
    };
    api.get_medias(&medias).await?.visit(&mut texts);
    (api.get_tags(&TagQuery::default()).await?).visit(&mut texts);
    (api.get_people(&PeopleQuery::default()).await?).visit(&mut texts);
    (api.get_series(&Default::default()).await?).visit(&mut texts);
    (api.get_movies(&Default::default()).await?).visit(&mut texts);
    (api.get_books(&Default::default()).await?).visit(&mut texts);
    // Wrong keys read one now and then, by chance; the right ones may meet a damaged one.
    if texts.unread > texts.read {
        return Err(Error::InvalidPassphrase);
    }
    Ok(Some(first.clone()))
}

/// Counts the texts of the first version that `keys` read, and those they don't.
struct FirstTexts<'a> {
    keys: &'a LibraryKeys,
    read: usize,
    unread: usize,
}

impl FirstTexts<'_> {
    fn count(&mut self, text: &str) {
        if !is_first_version_text(text) {
            return;
        }
        match self.keys.read_first_text(text) {
            Some(_) => self.read += 1,
            None => self.unread += 1,
        }
    }
}

impl Visitor for FirstTexts<'_> {
    fn text(&mut self, _of: v2::ItemType, text: &mut String) {
        self.count(text);
    }

    fn media(&mut self, media: &mut Media) {
        self.count(media.name.strip_suffix(".bin").unwrap_or(&media.name));
        let origin = media.origin.as_ref().and_then(|link| link.file.as_ref());
        for text in media.description.iter().chain(origin) {
            self.count(text);
        }
    }
}

/// Whether the server has nothing in a library.
async fn is_empty(api: &LibraryApi) -> Result<bool> {
    let query = MediaQuery {
        limit: Some(1),
        ..Default::default()
    };
    Ok(api.get_medias(&query).await?.is_empty()
        && api.get_tags(&TagQuery::default()).await?.is_empty()
        && api.get_people(&PeopleQuery::default()).await?.is_empty()
        && api.get_series(&Default::default()).await?.is_empty()
        && api.get_movies(&Default::default()).await?.is_empty()
        && api.get_books(&Default::default()).await?.is_empty())
}

impl Inner {
    /// The keyring of a library, as the server listed it last.
    fn keyring(&self, library: &str) -> Result<Option<Keyring>> {
        let text = self.library(library).and_then(|library| library.keyring);
        text.as_deref().map(parse_keyring).transpose()
    }

    /// Runs `change`, which changes the keyring of a library. When it fails, what the server
    /// told of the library meanwhile is followed then: another device may have changed it.
    async fn changing_keyring(
        self: &Arc<Self>,
        library: &str,
        change: impl Future<Output = Result<()>>,
    ) -> Result<()> {
        let changed = {
            let _changing = Changing::begin(self, library)?;
            change.await
        };
        if changed.is_err() {
            // What failed first is what the caller is to know.
            let _ = self.follow_keyring(library).await;
        }
        changed
    }

    /// Checks a keyring opened against what this device knows of the library's, then
    /// remembers it.
    async fn remember_keyring(&self, library: &str, ring: &OpenKeyring) -> Result<()> {
        let known = self.store.known_keyring(library).await?;
        if let Some(now) = check_known(ring, known.as_ref(), library)? {
            if known.as_ref() != Some(&now) {
                self.store.set_known_keyring(library, now).await?;
            }
            self.lock().know_keyring(library, now);
        }
        Ok(())
    }

    /// Before keeping `library` as the server lists it: one this device knows a keyring of
    /// stays encrypted, whatever the server says of it now. Nothing is sent to it in clear.
    pub(super) async fn recall_keyring(&self, library: &mut ServerLibraryForRead) -> Result<()> {
        if let Some(known) = self.store.known_keyring(&library.id).await? {
            library.crypt = Some(true);
            self.lock().know_keyring(&library.id, known);
        }
        Ok(())
    }

    /// What is known of the keyring of a library, if it has one: as its keys say, as this
    /// device remembers it, or as the server lists it.
    pub(super) fn keyring_kept(&self, library: &str) -> Option<KeyringKept> {
        let state = self.lock();
        let keys = state.keys.get(library).and_then(|keys| keys.get().ok());
        if let Some(keys) = keys.filter(|keys| keys.ring().is_some()) {
            return Some(KeyringKept {
                first_version: keys.v1().is_some(),
            });
        }
        if let Some(known) = state.known_keyrings.get(library) {
            return Some(KeyringKept {
                first_version: !known.v1_dropped,
            });
        }
        let listed = state.libraries.iter().find(|l| l.id == library);
        listed
            .is_some_and(|l| l.keyring.is_some())
            .then_some(KeyringKept {
                first_version: true,
            })
    }

    /// Takes the keyring the server lists now for a library unlocked here.
    pub(super) async fn follow_keyring(self: &Arc<Self>, library: &str) -> Result<()> {
        let cell = {
            let state = self.lock();
            if state.changing_keyrings.contains(library) {
                return Ok(());
            }
            match state.keys.get(library) {
                Some(cell) => cell.clone(),
                None => return Ok(()),
            }
        };
        let forgotten = cell.times_forgotten();
        // One missing or that can't be read changes nothing: what opens the library is here.
        let (Ok(held), Ok(Some(listed))) = (cell.get(), self.keyring(library)) else {
            return Ok(());
        };
        let Some(ring) = held.ring() else {
            // It moved to the second version on another device: its new passphrase is asked.
            self.forget_keys(library, &cell);
            return Ok(());
        };
        if *ring.keyring() == listed {
            return self.remember_keyring(library, ring).await;
        }
        let keys = ring.keys();
        // What opens the library: nothing else remembers that of a restored one.
        let open = KnownKeyring {
            key_id: ring.keyring().key_id(),
            revision: ring.keyring().revision(),
            v1_dropped: keys.v1.is_none(),
        };
        match listed.open_with_key(&keys.current) {
            Ok(newer) if newer.check_known(&open).is_err() => Ok(()),
            // Once confirmed, it never takes the one of another library with its key.
            Ok(newer) if held.writing_key().is_ok() && newer.writing_key(library).is_err() => {
                Ok(())
            }
            Ok(newer) => match self.remember_keyring(library, &newer).await {
                Ok(()) => {
                    let newer = LibraryKeys::of_keyring(library, newer);
                    let confirmed = held.writing_key().is_err() && newer.writing_key().is_ok();
                    // Locked meanwhile, it stays so.
                    if cell.set(newer, forgotten).is_ok() && confirmed {
                        // By an admin, on another device: its actions waited for that.
                        self.emit(MirrorEvent::Unlocked {
                            library: library.to_owned(),
                        });
                        self.replay();
                    }
                    Ok(())
                }
                // An older one: what opens the library stays.
                Err(Error::CryptoV2(_)) => Ok(()),
                Err(error) => Err(error),
            },
            // Another key than all those known here: made on another device.
            Err(v2::Error::WrongKey) if keys.find(&listed.key_id()).is_none() => {
                self.forget_keys(library, &cell);
                Ok(())
            }
            Err(_) => Ok(()),
        }
    }

    /// Locks a library: [`Mirror::forget_passphrase`].
    pub(super) fn forget_keys(&self, library: &str, keys: &KeyCell) {
        if keys.forget() {
            self.forget_hidden(library);
            self.emit(MirrorEvent::Locked {
                library: library.to_owned(),
            });
        }
    }

    /// The keys of a library, when it is encrypted and unlocked.
    pub(super) fn keys_of(&self, library: &str) -> Option<Arc<LibraryKeys>> {
        self.lock().keys.get(library)?.get().ok()
    }
}
