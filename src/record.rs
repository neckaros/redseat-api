//! The record of a media (`Media::record`): one encrypted text with everything about a
//! media of an encrypted library its server must not read, in the second version of the
//! format. The media's other fields say nothing: its name there is `<id>.bin`.
//!
//! A record is a JSON object with the names of [`Media`], and `sha256`, the hash of the
//! plain file. A name this version doesn't know stays in it when it is changed.

use redseat_crypto::v2::{self, MasterKey, ObjectEncryptor, Subject};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::error::{Error, Result};
use crate::library::{UploadFile, sealed_chunks};
use crate::library_keys::{LibraryKeys, thumb_subject};
use crate::transport::BoxStream;
use crate::types::media::{Media, MediaForUpdate};
use rs_plugin_common_interfaces::url::RsLink;

/// A record decrypted.
pub(crate) type Record = Map<String, Value>;

/// The type the server has for every file it can't read.
pub(crate) const HIDDEN_MIME: &str = "application/octet-stream";

/// What a record says of a media: of [`Media`], all the server must not know. What it
/// does by itself (`added`, `modified`, ratings, progress, backups) is not here, nor what
/// stays in clear beside (`type`, `created`, `width`, `height`, `duration`, relations).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Hidden {
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    mimetype: Option<String>,
    /// The plain file's.
    #[serde(skip_serializing_if = "Option::is_none")]
    size: Option<u64>,
    /// The plain file's, in lower case hexadecimal.
    #[serde(skip_serializing_if = "Option::is_none")]
    sha256: Option<String>,
    /// The file's own date: [`Media::modified`] is when the server changed the media.
    #[serde(skip_serializing_if = "Option::is_none")]
    modified: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    phash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    thumbhash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    focal: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    iso: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    color_space: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    icc: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    mp: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sspeed: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    f_number: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    orientation: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    acodecs: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    achan: Option<Vec<usize>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    vcodecs: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    fps: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bitrate: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    long: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    lat: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pages: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    origin: Option<RsLink>,
    #[serde(skip_serializing_if = "Option::is_none")]
    lang: Option<String>,
    /// The plain hash of the file it was made from.
    #[serde(skip_serializing_if = "Option::is_none")]
    original_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    original_id: Option<String>,
}

impl Hidden {
    fn into_record(self) -> Result<Record> {
        match serde_json::to_value(self) {
            Ok(Value::Object(record)) => Ok(record),
            _ => Err(Error::transport("media infos that don't fit in JSON")),
        }
    }
}

/// Splits `infos`, all in clear: what goes in the record, and what the server may read.
/// Every field is named here, so a new one has to be put on a side.
fn split(infos: MediaForUpdate) -> Result<(Record, MediaForUpdate)> {
    let MediaForUpdate {
        id,
        record,
        record_revision,
        kind,
        created,
        width,
        height,
        duration,
        progress,
        rating,
        add_tags,
        remove_tags,
        add_series,
        remove_series,
        add_people,
        remove_people,
        movie,
        remove_movie,
        book,
        remove_book,
        upload_id,
        ignore_origin_duplicate,
        name,
        description,
        mimetype,
        size,
        md5,
        original_hash,
        modified,
        orientation,
        color_space,
        icc,
        mp,
        vcodecs,
        acodecs,
        fps,
        bitrate,
        focal,
        iso,
        model,
        sspeed,
        f_number,
        pages,
        long,
        lat,
        gps,
        origin,
        lang,
        original_id,
        // Read by the server to find what goes with the file: it can't here, and must not
        // learn them.
        origin_url: _,
        tags_lookup: _,
        series_lookup: _,
        season: _,
        episode: _,
        people_lookup: _,
        // Of the first version.
        thumbsize: _,
        iv: _,
        // The server's to say.
        uploader: _,
        uploadkey: _,
    } = infos;
    // "lat, long", as the server reads it.
    let place = gps.as_deref().and_then(|gps| gps.split_once(','));
    let place = place.and_then(|(lat, long)| {
        let (lat, long) = (lat.trim().parse::<f64>(), long.trim().parse::<f64>());
        lat.ok().zip(long.ok())
    });
    let record_infos = Hidden {
        name,
        description,
        mimetype,
        size,
        sha256: md5,
        modified,
        focal,
        iso,
        color_space,
        icc,
        mp,
        sspeed,
        f_number,
        orientation: orientation.map(usize::from),
        acodecs,
        vcodecs,
        fps,
        bitrate,
        lat: lat.or(place.map(|(lat, _)| lat)),
        long: long.or(place.map(|(_, long)| long)),
        model,
        pages,
        origin,
        lang,
        original_hash,
        original_id,
        // Of files already in a library only.
        phash: None,
        thumbhash: None,
        achan: None,
    };
    let in_clear = MediaForUpdate {
        id,
        record,
        record_revision,
        kind,
        created,
        width,
        height,
        duration,
        progress,
        rating,
        add_tags,
        remove_tags,
        add_series,
        remove_series,
        add_people,
        remove_people,
        movie,
        remove_movie,
        book,
        remove_book,
        upload_id,
        ignore_origin_duplicate,
        ..Default::default()
    };
    Ok((record_infos.into_record()?, in_clear))
}

/// The record of a media of the first version, read in clear (`crate::texts`), whose plain
/// file has this hash and size: for a file replaced by one of the second version.
fn of_media(media: &Media, sha256: &str, size: u64) -> Result<Record> {
    let media = media.clone();
    Hidden {
        name: Some(media.name),
        description: media.description.filter(|text| !text.is_empty()),
        mimetype: Some(media.mimetype),
        size: Some(size),
        sha256: Some(sha256.to_owned()),
        modified: None,
        phash: media.phash,
        thumbhash: media.thumbhash,
        focal: media.focal,
        iso: media.iso,
        color_space: media.color_space,
        icc: media.icc,
        mp: media.mp,
        sspeed: media.sspeed,
        f_number: media.f_number,
        orientation: media.orientation,
        acodecs: media.acodecs,
        achan: media.achan,
        vcodecs: media.vcodecs,
        fps: media.fps,
        bitrate: media.bitrate,
        long: media.long,
        lat: media.lat,
        model: media.model,
        pages: media.pages,
        origin: media.origin,
        lang: media.lang,
        // One with a record has its keyed hash there.
        original_hash: (media.original_hash).filter(|hash| !hash.starts_with("h2.")),
        original_id: media.original_id,
    }
    .into_record()
}

/// The record of a media decrypted.
pub(crate) fn open(keys: &LibraryKeys, media: &str, record: &str) -> Result<Record> {
    let ring = keys.ring().ok_or(Error::PassphraseRequired)?;
    Ok(v2::decrypt_record(ring.keys(), media, record)?)
}

/// The hash of the plain file of a media, from its record.
pub(crate) fn sha256(record: &Record) -> Option<&str> {
    record.get("sha256")?.as_str()
}

/// Where the file of a media comes from, from its record.
#[cfg(all(feature = "app", feature = "mirror", not(target_arch = "wasm32")))]
pub(crate) fn origin(record: &Record) -> Option<RsLink> {
    serde_json::from_value(record.get("origin")?.clone()).ok()
}

/// The name in clear of a media whose real one is in its record.
fn hidden_name(media: &str) -> String {
    format!("{media}.bin")
}

/// A media with a record as the server should send it: what it has beside the record that
/// the record says is taken out, as none of it can be trusted. So a value there in the
/// local copy is one the user typed, not sent yet: it wins ([`reveal`]).
#[cfg(feature = "mirror")]
pub(crate) fn clean(media: &mut Media) {
    if media.record.is_some() {
        hide(media);
    }
}

/// Takes out of a media all that a record says.
pub(crate) fn hide(media: &mut Media) {
    media.name = hidden_name(&media.id);
    media.mimetype = HIDDEN_MIME.to_owned();
    let Media {
        description,
        phash,
        thumbhash,
        focal,
        iso,
        color_space,
        icc,
        mp,
        sspeed,
        f_number,
        orientation,
        acodecs,
        achan,
        vcodecs,
        fps,
        bitrate,
        long,
        lat,
        model,
        pages,
        origin,
        lang,
        original_id,
        iv,
        ..
    } = media;
    for text in [
        description,
        phash,
        thumbhash,
        color_space,
        icc,
        sspeed,
        model,
        lang,
        original_id,
        iv,
    ] {
        *text = None;
    }
    for number in [focal, iso, bitrate] {
        *number = None;
    }
    for number in [f_number, fps, long, lat] {
        *number = None;
    }
    for number in [orientation, pages] {
        *number = None;
    }
    for codecs in [acodecs, vcodecs] {
        *codecs = None;
    }
    *mp = None;
    *achan = None;
    *origin = None;
}

/// `media` with what its record says, but for what the user changed here since
/// ([`clean`]). False when its record can't be read.
pub(crate) fn reveal(keys: &LibraryKeys, media: &mut Media) -> bool {
    let Some(record) = &media.record else {
        return true;
    };
    let hidden = open(keys, &media.id, record)
        .ok()
        .and_then(|record| serde_json::from_value::<Hidden>(Value::Object(record)).ok());
    let Some(hidden) = hidden else {
        return false;
    };
    if let Some(name) = hidden.name
        && media.name == hidden_name(&media.id)
    {
        media.name = name;
    }
    if let Some(mimetype) = hidden.mimetype {
        media.mimetype = mimetype;
    }
    // The server's is the encrypted file's.
    media.size = hidden.size.or(media.size);
    fn fill<T>(to: &mut Option<T>, from: Option<T>) {
        if to.is_none() {
            *to = from;
        }
    }
    fill(&mut media.description, hidden.description);
    fill(&mut media.phash, hidden.phash);
    fill(&mut media.thumbhash, hidden.thumbhash);
    fill(&mut media.focal, hidden.focal);
    fill(&mut media.iso, hidden.iso);
    fill(&mut media.color_space, hidden.color_space);
    fill(&mut media.icc, hidden.icc);
    fill(&mut media.mp, hidden.mp);
    fill(&mut media.sspeed, hidden.sspeed);
    fill(&mut media.f_number, hidden.f_number);
    fill(&mut media.orientation, hidden.orientation);
    fill(&mut media.acodecs, hidden.acodecs);
    fill(&mut media.achan, hidden.achan);
    fill(&mut media.vcodecs, hidden.vcodecs);
    fill(&mut media.fps, hidden.fps);
    fill(&mut media.bitrate, hidden.bitrate);
    // Both, or neither: a place is changed whole.
    if media.lat.is_none() && media.long.is_none() {
        (media.lat, media.long) = (hidden.lat, hidden.long);
    }
    fill(&mut media.model, hidden.model);
    fill(&mut media.pages, hidden.pages);
    fill(&mut media.origin, hidden.origin);
    fill(&mut media.lang, hidden.lang);
    fill(&mut media.original_id, hidden.original_id);
    true
}

/// A change of a media for the server, from one in clear.
#[derive(Debug, Clone)]
pub(crate) struct RecordChange {
    /// What changes in the record, name by name.
    record: Record,
    /// The rest.
    pub(crate) in_clear: MediaForUpdate,
}

impl RecordChange {
    pub(crate) fn new(change: MediaForUpdate) -> Result<Self> {
        let (record, in_clear) = split(change)?;
        Ok(RecordChange { record, in_clear })
    }

    /// Whether the record changes.
    pub(crate) fn changes_record(&self) -> bool {
        !self.record.is_empty()
    }

    /// The change to send for `media`, as the server has it now.
    pub(crate) fn on(&self, keys: &LibraryKeys, media: &Media) -> Result<MediaForUpdate> {
        let mut update = self.in_clear.clone();
        let Some(stored) = media.record.as_deref().filter(|_| self.changes_record()) else {
            return Ok(update);
        };
        let key = writing_key(keys)?;
        let mut record = open(keys, &media.id, stored)?;
        for (name, value) in &self.record {
            // A text emptied is a text removed.
            match value.as_str() {
                Some("") => record.remove(name),
                _ => record.insert(name.clone(), value.clone()),
            };
        }
        update.record = Some(v2::encrypt_record(key, &media.id, &record)?);
        update.record_revision = media.record_revision;
        Ok(update)
    }
}

fn writing_key(keys: &LibraryKeys) -> Result<&MasterKey> {
    Ok(keys.writing_key()?.ok_or(v2::Error::WrongKey)?)
}

/// The keyed hash the server has in place of the SHA-256 of a file, given in hexadecimal.
pub(crate) fn keyed_hash(keys: &LibraryKeys, sha256: &str) -> Result<String> {
    Ok(v2::keyed_hash(writing_key(keys)?, &from_hex(sha256)?))
}

/// The keyed hash of the file a media was made from. One that is no SHA-256, as an old
/// media may have, stays in the record only.
fn keyed_original(keys: &LibraryKeys, hash: Option<&str>) -> Result<Option<String>> {
    (hash.filter(|hash| from_hex(hash).is_ok()))
        .map(|hash| keyed_hash(keys, hash))
        .transpose()
}

fn from_hex(sha256: &str) -> Result<[u8; 32]> {
    let malformed = || Error::malformed("not a SHA-256 in hexadecimal", None);
    if sha256.len() != 64 || !sha256.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(malformed());
    }
    let mut hash = [0; 32];
    for (byte, digits) in hash.iter_mut().zip(sha256.as_bytes().as_chunks::<2>().0) {
        let digits = std::str::from_utf8(digits).map_err(|_| malformed())?;
        *byte = u8::from_str_radix(digits, 16).map_err(|_| malformed())?;
    }
    Ok(hash)
}

/// The id of a new media: as the server's, never met twice.
fn new_media_id() -> Result<String> {
    let random = redseat_crypto::random_iv()?;
    Ok(random.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// A file about to be sent encrypted.
pub(crate) struct SealedFile {
    /// What goes with it: of a new media, or of the one it is the new file of.
    pub(crate) infos: MediaForUpdate,
    /// Its thumbnail, encrypted.
    pub(crate) thumb: Option<Vec<u8>>,
    /// Encrypts the file.
    pub(crate) encryptor: ObjectEncryptor,
    /// The size of the file encrypted.
    pub(crate) length: u64,
}

impl SealedFile {
    /// A new media: `infos` in clear, with the `size` and the hash (`md5`) of the plain
    /// file, and its thumbnail, a JPEG. `None` when the library has no keyring: its files
    /// are still sent in the first version of the format.
    pub(crate) fn new(
        keys: &LibraryKeys,
        infos: &MediaForUpdate,
        thumb: Option<&[u8]>,
    ) -> Result<Option<Self>> {
        if keys.writing_key()?.is_none() {
            return Ok(None);
        }
        let mut infos = infos.clone();
        let id = new_media_id()?;
        // Beside the record, the size it shows at: the server and the copy don't know that
        // the orientation turns it (`library::shown_size`).
        let turned = infos.orientation.is_some_and(|o| (5..=8).contains(&o));
        if turned && infos.mimetype.as_deref() != Some("image/avif") {
            std::mem::swap(&mut infos.width, &mut infos.height);
            infos.orientation = None;
        }
        let sha256 = infos.md5.clone().unwrap_or_default();
        let size = infos.size.unwrap_or(0);
        let original = infos.original_hash.clone();
        let (record, mut infos) = split(infos)?;
        infos.id = Some(id.clone());
        infos.original_hash = keyed_original(keys, original.as_deref())?;
        Self::seal(keys, &id, infos, record, &sha256, size, thumb).map(Some)
    }

    /// `media`, read in clear, with its file replaced by one of the second version: the
    /// plain file has this hash and `size`.
    pub(crate) fn replacing(
        keys: &LibraryKeys,
        media: &Media,
        sha256: &str,
        size: u64,
        thumb: Option<&[u8]>,
    ) -> Result<Self> {
        let record = match &media.record {
            // What it has that this version doesn't know stays.
            Some(record) => {
                let mut record = open(keys, &media.id, record)?;
                record.extend(of_media(media, sha256, size)?);
                record
            }
            None => of_media(media, sha256, size)?,
        };
        let original = record.get("originalHash").and_then(Value::as_str);
        let infos = MediaForUpdate {
            original_hash: keyed_original(keys, original)?,
            ..Default::default()
        };
        Self::seal(keys, &media.id, infos, record, sha256, size, thumb)
    }

    /// The body to send, from the bytes of the plain file, with what goes with it. Nothing
    /// around the bytes says what they are.
    pub(crate) fn upload(self, plain: BoxStream<Result<Vec<u8>>>) -> (MediaForUpdate, UploadFile) {
        let body = UploadFile {
            filename: "file".to_owned(),
            mime: HIDDEN_MIME.to_owned(),
            thumb: self.thumb,
            length: self.length,
            chunks: sealed_chunks(self.encryptor, plain),
        };
        (self.infos, body)
    }

    fn seal(
        keys: &LibraryKeys,
        id: &str,
        mut infos: MediaForUpdate,
        record: Record,
        sha256: &str,
        size: u64,
        thumb: Option<&[u8]>,
    ) -> Result<Self> {
        let key = writing_key(keys)?;
        infos.record = Some(v2::encrypt_record(key, id, &record)?);
        infos.md5 = Some(keyed_hash(keys, sha256)?);
        let encryptor = ObjectEncryptor::new(&Subject::media(id), key)?;
        let length = encryptor.header().stored_size(size)?;
        let thumb = thumb
            .map(|thumb| v2::encrypt_object(&thumb_subject(id), key, thumb))
            .transpose()?;
        Ok(SealedFile {
            infos,
            thumb,
            encryptor,
            length,
        })
    }
}

/// Whether `media`, which the server says has the file of this hash, really has it: its
/// record says so. A server that lies must not have a file forgotten that it never got.
pub(crate) fn has_file(keys: &LibraryKeys, media: &Media, hash: &str) -> bool {
    match &media.record {
        Some(record) => {
            open(keys, &media.id, record).is_ok_and(|record| sha256(&record) == Some(hash))
        }
        // Of the first version, which has nothing to check.
        None => keys.v1().is_some(),
    }
}

#[cfg(test)]
mod tests {
    use redseat_crypto::v2::{ItemType, OpenKeyring, V1Keys};
    use serde_json::json;

    use super::*;

    const HASH: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";

    fn keys() -> LibraryKeys {
        let v1 = V1Keys::from_password("secret");
        let ring = OpenKeyring::create("lib", "new words", Some(v1)).unwrap();
        LibraryKeys::of_keyring("lib", ring)
    }

    /// What the server has of a media added with `infos`.
    fn stored(infos: &MediaForUpdate) -> Media {
        let id = infos.id.clone().unwrap();
        Media {
            name: hidden_name(&id),
            id,
            mimetype: HIDDEN_MIME.into(),
            size: Some(999),
            md5: infos.md5.clone(),
            created: infos.created,
            record: infos.record.clone(),
            record_revision: Some(1),
            ..Default::default()
        }
    }

    fn sent() -> MediaForUpdate {
        MediaForUpdate {
            name: Some("IMG_0001.HEIC".into()),
            mimetype: Some("image/heic".into()),
            size: Some(42),
            md5: Some(HASH.into()),
            created: Some(7),
            gps: Some("48.85, 2.35".into()),
            model: Some("Phone".into()),
            upload_id: Some("up".into()),
            origin: Some(RsLink {
                platform: "ios".into(),
                id: "42".into(),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    #[test]
    fn nothing_the_server_must_not_know_is_in_clear() {
        let keys = keys();
        let sealed = SealedFile::new(&keys, &sent(), Some(b"jpeg"))
            .unwrap()
            .unwrap();
        let infos = serde_json::to_value(&sealed.infos).unwrap();
        let said: Vec<&String> = (infos.as_object().unwrap().iter())
            .filter(|(_, value)| !value.is_null() && **value != json!(false))
            .map(|(name, _)| name)
            .collect();
        assert_eq!(said, ["created", "id", "md5", "record", "uploadId"]);
        assert!(sealed.infos.md5.as_ref().unwrap().starts_with("h2."));
        assert_eq!(
            sealed.length,
            sealed.encryptor.header().stored_size(42).unwrap()
        );

        let mut media = stored(&sealed.infos);
        let thumb = sealed.thumb.unwrap();
        assert_eq!(keys.read_thumb(&media, &thumb).unwrap(), b"jpeg");
        assert!(has_file(&keys, &media, HASH));
        assert!(!has_file(&keys, &media, &HASH.replace('0', "1")));
        assert!(reveal(&keys, &mut media));
        assert_eq!(media.name, "IMG_0001.HEIC");
        assert_eq!(media.mimetype, "image/heic");
        assert_eq!(media.size, Some(42));
        assert_eq!((media.lat, media.long), (Some(48.85), Some(2.35)));
        assert_eq!(media.origin.unwrap().id, "42");
    }

    #[test]
    fn a_change_keeps_what_it_does_not_say_and_what_it_does_not_know() {
        let keys = keys();
        let key = keys.writing_key().unwrap().unwrap();
        let record = json!({"name": "a.jpg", "description": "Old", "later": [1, 2]});
        let media = Media {
            id: "a".into(),
            record: Some(v2::encrypt_record(key, "a", record.as_object().unwrap()).unwrap()),
            record_revision: Some(4),
            ..Default::default()
        };
        let change = RecordChange::new(MediaForUpdate {
            name: Some("b.jpg".into()),
            description: Some(String::new()),
            created: Some(3),
            ..Default::default()
        })
        .unwrap();
        let update = change.on(&keys, &media).unwrap();
        assert_eq!(update.record_revision, Some(4));
        assert_eq!((update.created, update.name), (Some(3), None));
        let record = open(&keys, "a", &update.record.unwrap()).unwrap();
        assert_eq!(
            Value::Object(record),
            json!({"name": "b.jpg", "later": [1, 2]})
        );
        // Another media's record is refused.
        assert!(open(&keys, "b", media.record.as_deref().unwrap()).is_err());

        let in_clear = RecordChange::new(MediaForUpdate {
            created: Some(3),
            ..Default::default()
        })
        .unwrap();
        assert!(!in_clear.changes_record());
        assert_eq!(in_clear.on(&keys, &media).unwrap().record, None);
    }

    #[test]
    fn what_the_server_says_beside_a_record_is_not_believed_and_what_is_typed_here_is() {
        let keys = keys();
        let sealed = SealedFile::new(&keys, &sent(), None).unwrap().unwrap();
        let mut media = Media {
            name: "another.jpg".into(),
            lat: Some(1.0),
            long: Some(1.0),
            description: Some("Not mine".into()),
            ..stored(&sealed.infos)
        };
        clean(&mut media);
        let mut shown = media.clone();
        assert!(reveal(&keys, &mut shown));
        assert_eq!(shown.name, "IMG_0001.HEIC");
        assert_eq!((shown.lat, shown.description), (Some(48.85), None));
        // Typed here since.
        media.name = "Beach.heic".into();
        (media.lat, media.long) = (Some(10.), Some(20.));
        assert!(reveal(&keys, &mut media));
        assert_eq!(media.name, "Beach.heic");
        assert_eq!((media.lat, media.long), (Some(10.), Some(20.)));
        // Not ours to read.
        let text = keys.write_text(ItemType::Tag, "x").unwrap();
        let mut other = Media {
            record: Some(text),
            ..Default::default()
        };
        assert!(!reveal(&keys, &mut other));
    }

    #[test]
    fn a_media_of_the_first_version_keeps_what_is_known_of_it() {
        let keys = keys();
        let before = Media {
            id: "0123456789abcdef".into(),
            name: "a.jpg".into(),
            mimetype: "image/jpeg".into(),
            size: Some(48),
            md5: Some(HASH.into()),
            phash: Some("p".into()),
            lat: Some(1.5),
            long: Some(2.5),
            original_hash: Some(HASH.into()),
            iv: Some("iv".into()),
            ..Default::default()
        };
        let sealed = SealedFile::replacing(&keys, &before, HASH, 40, None).unwrap();
        let hash = sealed.infos.original_hash.as_ref().unwrap();
        assert!(hash.starts_with("h2."));
        let mut after = stored(&MediaForUpdate {
            id: Some(before.id.clone()),
            ..sealed.infos
        });
        assert!(reveal(&keys, &mut after));
        assert_eq!(after.name, "a.jpg");
        assert_eq!((after.size, after.lat), (Some(40), Some(1.5)));
        assert_eq!(after.phash.as_deref(), Some("p"));
    }
}
