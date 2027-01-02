//! The keys of a library encrypted by its clients (`crypt`), and what they read and write.
//!
//! Such a library is in one of two versions of the format (redseat-crypto):
//! - the first one, without a keyring: two keys made from its passphrase;
//! - the second one, once it has a keyring ([`ServerLibraryForRead::keyring`]): random
//!   keys, which its passphrase opens. The keyring also has the keys of the first
//!   version while something of it is left, so both are read; only the second one is
//!   written.
//!
//! [`ServerLibraryForRead::keyring`]: crate::types::library::ServerLibraryForRead::keyring

use std::sync::{Arc, Mutex, PoisonError};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use redseat_crypto::v2::{
    self, ItemType, Keyring, KnownKeyring, MasterKey, OpenKeyring, Subject, V1Keys,
};

use crate::crypto::Key;
use crate::error::{Error, Result};
use crate::library::decrypt_media_data;
use crate::types::media::Media;

/// Where the folder of thumbnails is, as their encrypted files name it.
const THUMBS: &str = "thumbs";

/// A keyring as the server sends it.
pub(crate) fn parse_keyring(text: &str) -> Result<Keyring> {
    let bytes = (URL_SAFE_NO_PAD.decode(text))
        .map_err(|e| Error::malformed(format!("keyring of a library: {e}"), None))?;
    Ok(Keyring::parse(&bytes)?)
}

/// A keyring as the server takes it.
pub(crate) fn keyring_text(keyring: &Keyring) -> String {
    URL_SAFE_NO_PAD.encode(keyring.as_bytes())
}

/// Opens a keyring with its passphrase, off the caller's thread: it takes about 0.1 s and
/// 64 MiB.
pub(crate) async fn open_keyring(keyring: Keyring, passphrase: &str) -> Result<OpenKeyring> {
    let passphrase = passphrase.to_owned();
    match off_thread(move || keyring.open(&passphrase)).await? {
        Err(v2::Error::WrongPassphrase) => Err(Error::InvalidPassphrase),
        opened => Ok(opened?),
    }
}

/// `work` on a thread of its own; on wasm, which has none, here.
pub(crate) async fn off_thread<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T> {
    #[cfg(target_arch = "wasm32")]
    return Ok(work());
    #[cfg(not(target_arch = "wasm32"))]
    {
        let (done, result) = futures_channel::oneshot::channel();
        std::thread::Builder::new()
            .name("redseat-keys".to_owned())
            .spawn(move || {
                // The caller may have stopped waiting.
                let _ = done.send(work());
            })
            .map_err(|e| Error::transport(format!("cannot start a thread: {e}")))?;
        result
            .await
            .map_err(|_| Error::transport("the thread opening the keys stopped"))
    }
}

/// The keys of an unlocked library.
pub(crate) struct LibraryKeys {
    /// The library's id.
    library: String,
    kind: Keys,
}

enum Keys {
    /// Without a keyring.
    First(V1Keys),
    Ring(Box<OpenKeyring>),
}

impl LibraryKeys {
    /// The keys of a library without a keyring.
    pub(crate) fn of_passphrase(library: &str, passphrase: &str) -> Self {
        LibraryKeys {
            library: library.to_owned(),
            kind: Keys::First(V1Keys::from_password(passphrase)),
        }
    }

    pub(crate) fn of_keyring(library: &str, ring: OpenKeyring) -> Self {
        LibraryKeys {
            library: library.to_owned(),
            kind: Keys::Ring(Box::new(ring)),
        }
    }

    pub(crate) fn ring(&self) -> Option<&OpenKeyring> {
        match &self.kind {
            Keys::First(_) => None,
            Keys::Ring(ring) => Some(ring),
        }
    }

    /// The keys of the first version, while something may still be in it.
    pub(crate) fn v1(&self) -> Option<&V1Keys> {
        match &self.kind {
            Keys::First(keys) => Some(keys),
            Keys::Ring(ring) => ring.keys().v1.as_ref(),
        }
    }

    /// The key to write with; `None` in a library still in the first version.
    /// [`Error::KeyringNotConfirmed`] in a restored library an admin has not confirmed.
    pub(crate) fn writing_key(&self) -> Result<Option<&MasterKey>> {
        let Some(ring) = self.ring() else {
            return Ok(None);
        };
        match ring.writing_key(&self.library) {
            Ok(key) => Ok(Some(key)),
            Err(v2::Error::WrongObject) => Err(Error::KeyringNotConfirmed),
            Err(error) => Err(error.into()),
        }
    }

    /// A text of an item (`of`) decrypted; `None` when it is none these keys open.
    pub(crate) fn read_text(&self, of: ItemType, text: &str) -> Option<String> {
        if v2::is_encrypted_text(text) {
            return v2::decrypt_text(self.ring()?.keys(), of, text).ok();
        }
        self.read_first_text(text)
    }

    /// A text of the first version decrypted, as [`Self::read_text`].
    pub(crate) fn read_first_text(&self, text: &str) -> Option<String> {
        redseat_crypto::decrypt_text(&self.v1()?.text, text).ok()
    }

    /// A text of an item (`of`) as the server takes it. An empty one stays empty: it
    /// hides nothing, and read back it must still be empty.
    pub(crate) fn write_text(&self, of: ItemType, text: &str) -> Result<String> {
        if text.is_empty() {
            return Ok(String::new());
        }
        match self.writing_key()? {
            Some(key) => Ok(v2::encrypt_text(key, of, text)?),
            None => self.write_first_text(text),
        }
    }

    /// A text of a media of the first version, which has no record.
    pub(crate) fn write_first_text(&self, text: &str) -> Result<String> {
        if text.is_empty() {
            return Ok(String::new());
        }
        // A media left in the first version once its keys are gone can't be read either.
        let keys = self.v1().ok_or(v2::Error::WrongKey)?;
        Ok(redseat_crypto::encrypt_text(&keys.text, text)?)
    }

    /// The file of `media` decrypted, from all the server sends of it.
    pub(crate) fn read_file(&self, media: &Media, data: &[u8]) -> Result<Vec<u8>> {
        self.read_object(Subject::media(&media.id), media, data)
    }

    /// The thumbnail of `media` decrypted.
    pub(crate) fn read_thumb(&self, media: &Media, data: &[u8]) -> Result<Vec<u8>> {
        self.read_object(thumb_subject(&media.id), media, data)
    }

    fn read_object(&self, subject: Subject, media: &Media, data: &[u8]) -> Result<Vec<u8>> {
        if v2::is_object(data) {
            // Without a keyring yet: the library moved to the second version, and its new
            // passphrase was not given here.
            let ring = self.ring().ok_or(Error::PassphraseRequired)?;
            return Ok(v2::decrypt_object(data, &[subject], ring.keys())?);
        }
        // Said to be of the second version, it never passes for one of the first, which
        // proves nothing of what it holds.
        if media.record.is_some() {
            return Err(v2::Error::NotEncryptedV2.into());
        }
        let keys = self.v1().ok_or(v2::Error::NotEncryptedV2)?;
        decrypt_media_data(&keys.file, media, data)
    }

    /// A thumbnail of `media` as the server takes it.
    pub(crate) fn write_thumb(&self, media: &Media, image: &[u8]) -> Result<Vec<u8>> {
        match self.writing_key()? {
            Some(key) => Ok(v2::encrypt_object(&thumb_subject(&media.id), key, image)?),
            None => {
                let keys = self.v1().ok_or(v2::Error::WrongKey)?;
                let iv = (media.iv.as_deref())
                    .ok_or_else(|| Error::malformed("encrypted media without IV", None))?;
                let iv = crate::library::decode_iv(iv)?;
                Ok(redseat_crypto::encrypt_buffer(&keys.file, &iv, image))
            }
        }
    }
}

/// What the encrypted thumbnail of a media says it is.
pub(crate) fn thumb_subject(media: &str) -> Subject {
    Subject::image(THUMBS, media, None)
}

/// Where the keys of an encrypted library are: one place shared by every handle that
/// reads the library (the clones of a [`LibraryApi`](crate::LibraryApi), the copy and
/// each connection it makes, the readers of its files), so forgetting them locks them all
/// at once. A reader takes them as it decrypts, after what it fetched arrived, never
/// before.
#[derive(Clone, Default)]
pub(crate) struct KeyCell(Arc<Mutex<HeldKeys>>);

#[derive(Default)]
struct HeldKeys {
    keys: Option<Arc<LibraryKeys>>,
    /// How many times they were forgotten: a passphrase whose check began before is
    /// not kept.
    forgotten: u64,
}

impl std::fmt::Debug for KeyCell {
    // Never print the keys.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KeyCell")
            .field("set", &self.is_set())
            .finish_non_exhaustive()
    }
}

impl KeyCell {
    fn lock(&self) -> std::sync::MutexGuard<'_, HeldKeys> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn is_set(&self) -> bool {
        self.lock().keys.is_some()
    }

    /// The keys ([`Error::PassphraseRequired`] while locked).
    pub(crate) fn get(&self) -> Result<Arc<LibraryKeys>> {
        self.lock().keys.clone().ok_or(Error::PassphraseRequired)
    }

    /// The key of the files of the first version.
    pub(crate) fn first_file_key(&self) -> Result<Key> {
        let keys = self.get()?;
        Ok(keys.v1().ok_or(v2::Error::WrongKey)?.file)
    }

    /// How many times the keys were forgotten, to give back to [`Self::set`].
    pub(crate) fn times_forgotten(&self) -> u64 {
        self.lock().forgotten
    }

    /// Keeps `keys`, read while the library had been forgotten `forgotten` times.
    /// [`Error::PassphraseRequired`] when it was forgotten since.
    pub(crate) fn set(&self, keys: LibraryKeys, forgotten: u64) -> Result<()> {
        let mut held = self.lock();
        if held.forgotten != forgotten {
            return Err(Error::PassphraseRequired);
        }
        held.keys = Some(Arc::new(keys));
        Ok(())
    }

    /// Forgets the keys. False when there were none.
    pub(crate) fn forget(&self) -> bool {
        let mut held = self.lock();
        held.forgotten += 1;
        held.keys.take().is_some()
    }
}

/// Checks a keyring opened against what this device knows of the library's (`known`): an
/// older one may be given back to it by whoever holds the server, to have files written
/// with a passphrase that leaked since. Gives what to remember now.
#[cfg(feature = "mirror")]
pub(crate) fn check_known(
    ring: &OpenKeyring,
    known: Option<&KnownKeyring>,
    library: &str,
) -> Result<Option<KnownKeyring>> {
    if let Some(known) = known {
        ring.check_known(known)?;
    }
    Ok(ring.to_remember(library))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn media(id: &str) -> Media {
        Media {
            id: id.into(),
            ..Default::default()
        }
    }

    fn ring(v1: Option<&str>) -> LibraryKeys {
        let v1 = v1.map(V1Keys::from_password);
        LibraryKeys::of_keyring("lib", OpenKeyring::create("lib", "new words", v1).unwrap())
    }

    #[test]
    fn a_library_with_a_keyring_reads_both_versions_and_writes_the_second() {
        let first = LibraryKeys::of_passphrase("lib", "secret");
        let both = ring(Some("secret"));
        let old = first.write_text(ItemType::Tag, "Holidays").unwrap();
        assert!(!v2::is_encrypted_text(&old));
        assert_eq!(
            both.read_text(ItemType::Tag, &old).as_deref(),
            Some("Holidays")
        );
        let new = both.write_text(ItemType::Tag, "Holidays").unwrap();
        assert!(v2::is_encrypted_text(&new));
        assert_eq!(
            both.read_text(ItemType::Tag, &new).as_deref(),
            Some("Holidays")
        );
        // As another item's, or without its key: nothing.
        assert_eq!(both.read_text(ItemType::Person, &new), None);
        assert_eq!(first.read_text(ItemType::Tag, &new), None);
        assert_eq!(both.write_text(ItemType::Tag, "").unwrap(), "");
        // Once the keys of the first version are gone.
        assert_eq!(ring(None).read_text(ItemType::Tag, &old), None);
        assert!(ring(None).write_first_text("x").is_err());
    }

    #[test]
    fn a_thumbnail_is_read_as_the_one_of_its_media_only() {
        let keys = ring(Some("secret"));
        let sent = keys.write_thumb(&media("a"), b"jpeg").unwrap();
        assert_eq!(keys.read_thumb(&media("a"), &sent).unwrap(), b"jpeg");
        assert!(keys.read_thumb(&media("b"), &sent).is_err());
        assert!(keys.read_file(&media("a"), &sent).is_err());
        let first = LibraryKeys::of_passphrase("lib", "secret");
        assert!(matches!(
            first.read_thumb(&media("a"), &sent),
            Err(Error::PassphraseRequired)
        ));
    }

    #[test]
    fn a_media_with_a_record_is_never_read_in_the_first_version() {
        let iv = base64::engine::general_purpose::STANDARD.encode([1; 16]);
        let old = Media {
            iv: Some(iv),
            ..media("a")
        };
        let first = LibraryKeys::of_passphrase("lib", "secret");
        let sent = first.write_thumb(&old, b"jpeg").unwrap();
        let keys = ring(Some("secret"));
        assert_eq!(keys.read_thumb(&old, &sent).unwrap(), b"jpeg");
        let new = Media {
            record: Some("v2.x".into()),
            ..old
        };
        assert!(keys.read_thumb(&new, &sent).is_err());
    }

    #[test]
    fn a_restored_library_is_read_but_not_written() {
        let ring = OpenKeyring::create("before", "new words", None).unwrap();
        let text = LibraryKeys::of_keyring("before", ring.clone())
            .write_text(ItemType::Tag, "Holidays")
            .unwrap();
        let keys = LibraryKeys::of_keyring("after", ring);
        assert_eq!(
            keys.read_text(ItemType::Tag, &text).as_deref(),
            Some("Holidays")
        );
        assert!(matches!(
            keys.write_text(ItemType::Tag, "Holidays"),
            Err(Error::KeyringNotConfirmed)
        ));
    }

    #[test]
    fn keys_forgotten_during_their_check_are_not_kept() {
        let cell = KeyCell::default();
        let forgotten = cell.times_forgotten();
        assert!(!cell.forget());
        let keys = || LibraryKeys::of_passphrase("lib", "secret");
        assert!(matches!(
            cell.set(keys(), forgotten),
            Err(Error::PassphraseRequired)
        ));
        cell.set(keys(), cell.times_forgotten()).unwrap();
        assert!(cell.is_set() && cell.forget() && !cell.is_set());
    }
}
