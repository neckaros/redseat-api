//! Random access to the files of encrypted (`crypt`) libraries, for players that
//! stream and seek.
//!
//! A file is in one of two versions of the format (redseat-crypto).
//!
//! In the second one (the media has a `record`), it is a header, then chunks of 64 KiB
//! encrypted each on its own (AES-256-GCM): the whole object is served by ranges, a read
//! takes the chunks it needs, and only bytes proved to be the file's come out. Its size is
//! proved too, by its last chunk, read at the opening.
//!
//! In the first one, a media file is stored as a header, the encrypted thumbnail, then the encrypted
//! data (redseat-crypto, AES-256-CBC with PKCS#7 padding and the media's IV). The
//! server serves the data part with range requests (redseat_rust `docs/MEDIA_FILES.md`).
//! CBC decrypts any block on its own: plaintext block `i` is `AES-decrypt(C[i]) XOR
//! C[i-1]`, with the media's IV before block 0. So [`EncryptedMediaReader::read_at`]
//! fetches only the blocks it needs and the one before them.
//!
//! The decryption goes through redseat-crypto's one-shot functions. Those check the
//! PKCS#7 padding, which only the last block of the data has: blocks from the middle
//! of the data get a padding block appended, encrypted from their last block with
//! the key, so they decrypt to exactly their plaintext.

use std::ops::Range;
use std::sync::{Arc, Mutex, PoisonError};

use redseat_crypto::v2::{self, Layout, ObjectDecryptor, ObjectHeader, Subject};

use crate::crypto::{Iv, Key};
use crate::error::{Error, Result};
use crate::library::LibraryApi;
use crate::library_keys::KeyCell;
use crate::transport::{Request, Response};

/// AES block size.
const BLOCK: u64 = 16;

/// Bytes read first of an object: more than its header, which is about 100.
const START: u64 = 1024;

/// Reads the plaintext of an encrypted media by ranges. Get one with
/// [`LibraryApi::open_encrypted_media`], or for a file kept on this device with
/// [`Downloads::source`](crate::app::downloads::Downloads::source). Cheap to clone.
/// Once the library's passphrase is forgotten, its reads fail with
/// [`Error::PassphraseRequired`], those under way too.
#[derive(Clone)]
pub struct EncryptedMediaReader {
    source: DataSource,
    /// Read at each decryption: the library may have been locked since.
    keys: KeyCell,
    form: Form,
    /// Bytes of plaintext.
    len: u64,
}

/// The version of the format a file is in.
#[derive(Clone)]
enum Form {
    First {
        iv: Iv,
        /// Bytes of encrypted data, a multiple of 16.
        data_len: u64,
    },
    Second(Arc<Object>),
}

/// A file of the second version.
struct Object {
    subject: Subject,
    header: ObjectHeader,
    layout: Layout,
    /// The stored chunks the last read ended with, encrypted: a player that reads on
    /// asks for the same chunk several times.
    last: Mutex<Option<(u64, Vec<u8>)>>,
}

/// How to read a media's file.
pub(crate) enum MediaForm {
    /// The IV, and the size of the data when known.
    First { iv: Iv, size: Option<u64> },
    /// The media's id.
    Second(String),
}

/// Where the encrypted data is read: from the server by range requests, or from a
/// file holding the data part as the server serves it (a download kept offline).
// One per reader: its size does not matter.
#[allow(clippy::large_enum_variant)]
#[derive(Clone)]
enum DataSource {
    Server {
        library: LibraryApi,
        media_id: String,
    },
    /// Read on `runtime`'s blocking threads, so any executor can await the reader.
    #[cfg(all(feature = "app", feature = "mirror", not(target_arch = "wasm32")))]
    File {
        path: std::path::PathBuf,
        runtime: tokio::runtime::Handle,
    },
}

impl std::fmt::Debug for EncryptedMediaReader {
    // Never print the key.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let source = match &self.source {
            DataSource::Server { media_id, .. } => media_id.clone(),
            #[cfg(all(feature = "app", feature = "mirror", not(target_arch = "wasm32")))]
            DataSource::File { path, .. } => path.display().to_string(),
        };
        f.debug_struct("EncryptedMediaReader")
            .field("source", &source)
            .field("len", &self.len)
            .finish_non_exhaustive()
    }
}

/// A range of the encrypted data to fetch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DataRange {
    /// From the first to the last byte, inclusive.
    Bytes(u64, u64),
    /// The last bytes.
    Suffix(u64),
}

impl DataRange {
    fn header(self) -> String {
        match self {
            DataRange::Bytes(start, end) => format!("bytes={start}-{end}"),
            DataRange::Suffix(count) => format!("bytes=-{count}"),
        }
    }
}

/// The blocks to fetch to read plaintext `offset..end` of `data_len` bytes of data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Span {
    /// The first and last block holding the plaintext.
    first: u64,
    last: u64,
    /// The bytes to fetch: the blocks, and the one before them (their IV) if any.
    fetch: (u64, u64),
}

fn span(offset: u64, end: u64) -> Span {
    let (first, last) = (offset / BLOCK, (end - 1) / BLOCK);
    Span {
        first,
        last,
        fetch: (first.saturating_sub(1) * BLOCK, (last + 1) * BLOCK - 1),
    }
}

fn to_block(bytes: &[u8]) -> Result<Iv> {
    bytes
        .try_into()
        .map_err(|_| Error::malformed("encrypted data is not made of whole blocks", None))
}

/// Decrypts whole CBC blocks that follow `prev` (the previous ciphertext block, or
/// the IV). `last_of_data`: they end the data, padding included.
fn decrypt_blocks(key: &Key, prev: &Iv, blocks: &[u8], last_of_data: bool) -> Result<Vec<u8>> {
    if blocks.is_empty() || !blocks.len().is_multiple_of(BLOCK as usize) {
        return Err(Error::malformed(
            "encrypted data is not made of whole blocks",
            None,
        ));
    }
    if last_of_data {
        return Ok(redseat_crypto::decrypt_buffer(key, prev, blocks)?);
    }
    // A block encrypted from the last one decrypts to a full padding block.
    let last = to_block(&blocks[blocks.len() - BLOCK as usize..])?;
    let mut with_padding = blocks.to_vec();
    with_padding.extend(redseat_crypto::encrypt_buffer(key, &last, &[]));
    Ok(redseat_crypto::decrypt_buffer(key, prev, &with_padding)?)
}

/// The total of a `Content-Range: bytes a-b/total` header.
fn content_range_total(response: &Response) -> Option<u64> {
    response
        .header("content-range")?
        .rsplit('/')
        .next()?
        .trim()
        .parse()
        .ok()
}

impl EncryptedMediaReader {
    pub(crate) async fn open(
        library: LibraryApi,
        media_id: String,
        keys: KeyCell,
        form: MediaForm,
    ) -> Result<Self> {
        let source = DataSource::Server { library, media_id };
        Self::open_source(source, keys, form).await
    }

    /// An encrypted media in a file of this device, as the server serves it by ranges,
    /// read on `runtime`.
    #[cfg(all(feature = "app", feature = "mirror", not(target_arch = "wasm32")))]
    pub(crate) async fn open_file(
        path: std::path::PathBuf,
        runtime: tokio::runtime::Handle,
        keys: KeyCell,
        form: MediaForm,
    ) -> Result<Self> {
        Self::open_source(DataSource::File { path, runtime }, keys, form).await
    }

    async fn open_source(source: DataSource, keys: KeyCell, form: MediaForm) -> Result<Self> {
        match form {
            MediaForm::First { iv, size } => Self::open_first(source, keys, iv, size).await,
            MediaForm::Second(media) => Self::open_object(source, keys, &media).await,
        }
    }

    /// Opens a file of the second version: its header, then its last chunk, which proves
    /// its size.
    async fn open_object(source: DataSource, keys: KeyCell, media: &str) -> Result<Self> {
        let (start, stored) = source.fetch(DataRange::Bytes(0, START - 1)).await?;
        let length = ObjectHeader::length(&start)?;
        let header = if length <= start.len() {
            ObjectHeader::parse(&start)?
        } else {
            let whole = DataRange::Bytes(0, (length as u64).saturating_sub(1));
            ObjectHeader::parse(&source.fetch(whole).await?.0)?
        };
        let layout = header.layout(stored)?;
        let object = Object {
            subject: Subject::media(media),
            header,
            layout,
            last: Mutex::default(),
        };
        let last = layout.last_chunk();
        let chunk = if stored <= start.len() as u64 {
            (start.get(last.start as usize..last.end as usize))
                .ok_or(v2::Error::Truncated)?
                .to_vec()
        } else {
            source.fetch_exactly(&last).await?
        };
        let keys_now = keys.get()?;
        let ring = keys_now.ring().ok_or(Error::PassphraseRequired)?;
        let cipher = (object.header).cipher(std::slice::from_ref(&object.subject), ring.keys())?;
        let len = cipher.check_size(&layout, &chunk)?;
        *object.last() = Some((last.start, chunk));
        Ok(EncryptedMediaReader {
            source,
            keys,
            form: Form::Second(Arc::new(object)),
            len,
        })
    }

    async fn open_first(
        source: DataSource,
        keys: KeyCell,
        iv: Iv,
        size: Option<u64>,
    ) -> Result<Self> {
        let mut reader = EncryptedMediaReader {
            source,
            keys,
            form: Form::First { iv, data_len: 0 },
            len: 0,
        };
        // The server writes no data for an empty file.
        if size == Some(0) {
            return Ok(reader);
        }
        // The last two blocks: the data size, and the padding of the last one.
        let (tail, data_len) = (reader.source).fetch(DataRange::Suffix(2 * BLOCK)).await?;
        if data_len == 0 || !data_len.is_multiple_of(BLOCK) || tail.len() < BLOCK as usize {
            return Err(Error::malformed(
                format!("encrypted data of {data_len} bytes is not made of whole blocks"),
                None,
            ));
        }
        let (prev, last) = match tail.len() {
            32 => (to_block(&tail[..16])?, &tail[16..]),
            _ => (iv, &tail[tail.len() - 16..]),
        };
        let last_plain = decrypt_blocks(&reader.keys.first_file_key()?, &prev, last, true)?;
        reader.form = Form::First { iv, data_len };
        reader.len = data_len - BLOCK + last_plain.len() as u64;
        Ok(reader)
    }

    /// The plaintext size, in bytes.
    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Up to `len` bytes of plaintext from `offset`: fewer at the end, none past it.
    pub async fn read_at(&self, offset: u64, len: usize) -> Result<Vec<u8>> {
        if offset >= self.len || len == 0 {
            return Ok(Vec::new());
        }
        let end = offset.saturating_add(len as u64).min(self.len);
        let (iv, data_len) = match &self.form {
            Form::First { iv, data_len } => (*iv, *data_len),
            Form::Second(object) => return self.read_object(object, offset..end).await,
        };
        let span = span(offset, end);
        let fetched = (self.source)
            .fetch_exactly(&(span.fetch.0..span.fetch.1 + 1))
            .await?;
        let (prev, blocks) = if span.first == 0 {
            (iv, &fetched[..])
        } else {
            (to_block(&fetched[..16])?, &fetched[16..])
        };
        let last_of_data = span.last == data_len / BLOCK - 1;
        let plain = decrypt_blocks(&self.keys.first_file_key()?, &prev, blocks, last_of_data)?;
        let skip = (offset - span.first * BLOCK) as usize;
        let take = (end - offset) as usize;
        plain
            .get(skip..skip + take)
            .map(<[u8]>::to_vec)
            .ok_or_else(|| Error::malformed("encrypted data shorter than expected", None))
    }

    /// Reads `plain` of a file of the second version: the chunks that hold it.
    async fn read_object(&self, object: &Object, plain: Range<u64>) -> Result<Vec<u8>> {
        let stored = object.layout.stored_range(plain.clone())?;
        // The chunk kept is the first one of this read, or none of it.
        let mut bytes = match &*object.last() {
            Some((at, chunk)) if *at == stored.start => chunk.clone(),
            _ => Vec::new(),
        };
        let left = stored.start + bytes.len() as u64..stored.end;
        if !left.is_empty() {
            bytes.extend(self.source.fetch_exactly(&left).await?);
        }
        // Read after the fetch: the library may have been locked meanwhile.
        let keys = self.keys.get()?;
        let ring = keys.ring().ok_or(Error::PassphraseRequired)?;
        let cipher = (object.header).cipher(std::slice::from_ref(&object.subject), ring.keys())?;
        let length = (plain.end - plain.start) as usize;
        let mut decryptor = ObjectDecryptor::range(cipher, &object.layout, plain.clone())?;
        let mut out = Vec::with_capacity(length);
        decryptor.update_into(&bytes, &mut out)?;
        decryptor.finish_into(&mut out)?;
        // Its last chunk alone.
        let last = object.layout.stored_range(plain.end - 1..plain.end)?;
        let from = (last.start - stored.start) as usize;
        *object.last() = Some((last.start, bytes.split_off(from)));
        Ok(out)
    }
}

impl Object {
    fn last(&self) -> std::sync::MutexGuard<'_, Option<(u64, Vec<u8>)>> {
        self.last.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl DataSource {
    /// Fetches these bytes, all of them.
    async fn fetch_exactly(&self, range: &Range<u64>) -> Result<Vec<u8>> {
        let asked = range.end - range.start;
        let last = range.end.saturating_sub(1);
        let (bytes, _) = self.fetch(DataRange::Bytes(range.start, last)).await?;
        if bytes.len() as u64 != asked {
            return Err(Error::malformed(
                format!(
                    "asked for {asked} bytes of encrypted data, got {}",
                    bytes.len()
                ),
                None,
            ));
        }
        Ok(bytes)
    }

    /// Fetches a range of the stored bytes; returns it and their size.
    async fn fetch(&self, range: DataRange) -> Result<(Vec<u8>, u64)> {
        let (library, media_id) = match self {
            DataSource::Server { library, media_id } => (library, media_id),
            #[cfg(all(feature = "app", feature = "mirror", not(target_arch = "wasm32")))]
            DataSource::File { path, runtime } => {
                let path = path.clone();
                return (runtime.spawn_blocking(move || read_file_range(&path, range)))
                    .await
                    .map_err(|error| Error::Storage {
                        message: format!("cannot read the downloaded file: {error}"),
                    })?;
            }
        };
        let request = Request::get(library.media_path(media_id)).header("Range", range.header());
        let response = library.client().request(request).await?;
        // An older server ignores the range and sends the whole data.
        let total = match (response.status, content_range_total(&response)) {
            (206, Some(total)) => total,
            _ => {
                return Err(Error::malformed(
                    "the server cannot serve parts of encrypted files: it needs an update",
                    None,
                ));
            }
        };
        Ok((response.body, total))
    }
}

/// A range of a file holding encrypted data, and the file's size.
#[cfg(all(feature = "app", feature = "mirror", not(target_arch = "wasm32")))]
fn read_file_range(path: &std::path::Path, range: DataRange) -> Result<(Vec<u8>, u64)> {
    use std::io::{Read as _, Seek as _};
    let storage = |error: std::io::Error| Error::Storage {
        message: format!("cannot read the downloaded file: {error}"),
    };
    let mut file = std::fs::File::open(path).map_err(storage)?;
    let total = file.metadata().map_err(storage)?.len();
    let (start, end) = match range {
        DataRange::Bytes(start, end) => (start, end.min(total.saturating_sub(1))),
        DataRange::Suffix(count) => (total.saturating_sub(count), total.saturating_sub(1)),
    };
    if total == 0 || start > end {
        return Ok((Vec::new(), total));
    }
    file.seek(std::io::SeekFrom::Start(start))
        .map_err(storage)?;
    let mut bytes = vec![0; (end - start + 1) as usize];
    file.read_exact(&mut bytes).map_err(storage)?;
    Ok((bytes, total))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use base64::Engine;

    use super::{EncryptedMediaReader, MediaForm, span};
    use crate::client::{ClientOptions, RedseatClient};
    use crate::cloud::ServerToken;
    use crate::library::LibraryApi;
    use crate::library_keys::LibraryKeys;
    use crate::test_support::FakeTransport;
    use crate::transport::{Request, Response};
    use crate::types::media::Media;

    /// The encrypted data part of a file holding `plain`, as the server stores it.
    fn encrypted_data(key: &[u8; 32], iv: &[u8; 16], plain: &[u8]) -> Vec<u8> {
        let file = redseat_crypto::encrypt_file_bytes(
            key,
            iv,
            plain,
            Some("video/mp4"),
            Some((b"thumb", "image/jpeg")),
            None,
        )
        .unwrap();
        let header = redseat_crypto::FileHeader::decode(&file).unwrap();
        file[header.data_offset() as usize..].to_vec()
    }

    /// Answers range requests on `data` as the server does since range support:
    /// 206 with a Content-Range relative to the data.
    fn serve_ranges(data: &[u8], request: &Request) -> Response {
        let range = request
            .headers
            .iter()
            .find(|(name, _)| name == "Range")
            .map(|(_, value)| value.trim_start_matches("bytes=").to_owned())
            .expect("a range request");
        let total = data.len() as u64;
        let (start, end) = match range.split_once('-').unwrap() {
            ("", count) => (total.saturating_sub(count.parse().unwrap()), total - 1),
            (start, "") => (start.parse().unwrap(), total - 1),
            (start, end) => (
                start.parse().unwrap(),
                end.parse::<u64>().unwrap().min(total - 1),
            ),
        };
        Response {
            status: 206,
            headers: vec![(
                "content-range".into(),
                format!("bytes {start}-{end}/{total}"),
            )],
            body: data[start as usize..=end as usize].to_vec(),
        }
    }

    fn library(fake: Arc<FakeTransport>) -> LibraryApi {
        let client = RedseatClient::new(ClientOptions::new(fake));
        client.set_token(ServerToken {
            token: "t".into(),
            expires: i64::MAX,
        });
        let library = serde_json::from_value(serde_json::json!({
            "id": "lib", "name": "Vault", "source": "PathProvider", "type": "photos", "crypt": true
        }))
        .unwrap();
        let api = LibraryApi::new(client, library);
        api.set_unchecked("secret");
        api
    }

    fn media(iv: &[u8; 16], size: u64) -> Media {
        Media {
            id: "m1".into(),
            size: Some(size),
            iv: Some(base64::engine::general_purpose::STANDARD.encode(iv)),
            ..Default::default()
        }
    }

    #[test]
    fn fetches_the_blocks_and_the_one_before() {
        // Inside block 0: no block before it.
        assert_eq!(span(3, 10).fetch, (0, 15));
        // Across blocks 1 and 2: from block 0, their IV.
        let crossing = span(20, 40);
        assert_eq!((crossing.first, crossing.last), (1, 2));
        assert_eq!(crossing.fetch, (0, 47));
        assert_eq!(span(160, 161).fetch, (144, 175));
    }

    #[tokio::test]
    async fn reads_any_range_of_the_plaintext() {
        let key = redseat_crypto::derive_key("secret");
        let iv = redseat_crypto::random_iv().unwrap();
        for size in [1usize, 15, 16, 17, 31, 32, 1000, 4096] {
            let plain: Vec<u8> = (0..size).map(|i| (i * 7 % 251) as u8).collect();
            let data = encrypted_data(&key, &iv, &plain);
            let served = data.clone();
            let fake = FakeTransport::new(move |request| {
                assert_eq!(request.path, "/libraries/lib/medias/m1");
                Ok(serve_ranges(&served, request))
            });
            let api = library(fake.clone());
            let reader = api
                .open_encrypted_media(&media(&iv, data.len() as u64))
                .await
                .unwrap();
            assert_eq!(reader.len(), size as u64, "size {size}");

            let reads = [
                (0, 5),
                (0, size),
                (size / 2, 40),
                (15, 2),
                (16, 16),
                (size.saturating_sub(3), 10),
            ];
            for (offset, len) in reads {
                let got = reader.read_at(offset as u64, len).await.unwrap();
                let end = (offset + len).min(size);
                let expected = plain.get(offset..end).unwrap_or_default();
                assert_eq!(got, expected, "size {size}, read {offset}+{len}");
            }
            assert!(reader.read_at(size as u64, 10).await.unwrap().is_empty());
            // Only the blocks needed are fetched: a read of 5 bytes, one block.
            let requests = fake.requests();
            let first_read = &requests[1];
            assert!(
                first_read
                    .headers
                    .contains(&("Range".to_owned(), "bytes=0-15".to_owned())),
                "{:?}",
                first_read.headers
            );
        }
    }

    /// A download kept offline holds the data part as the server serves it.
    #[cfg(all(feature = "app", feature = "mirror"))]
    #[tokio::test]
    async fn reads_a_downloaded_file_by_ranges() {
        let key = redseat_crypto::derive_key("secret");
        let keys = super::KeyCell::default();
        let unlock = || {
            let secret = LibraryKeys::of_passphrase("lib", "secret");
            keys.set(secret, keys.times_forgotten()).unwrap();
        };
        unlock();
        let iv = redseat_crypto::random_iv().unwrap();
        let path = std::env::temp_dir().join(format!(
            "redseat-encrypted-file-{}-{}",
            std::process::id(),
            crate::client::now_ms()
        ));
        for size in [1usize, 16, 17, 1000] {
            let plain: Vec<u8> = (0..size).map(|i| (i * 7 % 251) as u8).collect();
            std::fs::write(&path, encrypted_data(&key, &iv, &plain)).unwrap();
            let reader = super::EncryptedMediaReader::open_file(
                path.clone(),
                tokio::runtime::Handle::current(),
                keys.clone(),
                MediaForm::First { iv, size: None },
            )
            .await
            .unwrap();
            assert_eq!(reader.len(), size as u64);
            assert_eq!(reader.read_at(0, size).await.unwrap(), plain);
            let middle = reader.read_at(size as u64 / 2, 20).await.unwrap();
            let end = (size / 2 + 20).min(size);
            assert_eq!(middle, plain[size / 2..end]);
            // Locked, an open reader gives nothing more.
            keys.forget();
            let error = reader.read_at(0, size).await.unwrap_err();
            assert_eq!(error.kind(), crate::ErrorKind::PassphraseRequired);
            unlock();
        }
        std::fs::remove_file(&path).unwrap();
    }

    #[tokio::test]
    async fn an_empty_file_needs_no_request() {
        let fake = FakeTransport::new(|_| panic!("no request"));
        let reader = library(fake)
            .open_encrypted_media(&media(&[0; 16], 0))
            .await
            .unwrap();
        assert!(reader.is_empty());
        assert!(reader.read_at(0, 10).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn says_when_the_server_needs_an_update() {
        let key = redseat_crypto::derive_key("secret");
        let iv = [3u8; 16];
        let data = encrypted_data(&key, &iv, b"a video");
        // An older server ignores the range: 200 with the whole data.
        let fake = FakeTransport::new(move |_| Ok(FakeTransport::bytes(data.clone())));
        let error = library(fake)
            .open_encrypted_media(&media(&iv, 16))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("update"), "{error}");
    }

    #[tokio::test]
    async fn a_wrong_key_fails_on_open() {
        let iv = [5u8; 16];
        let data = encrypted_data(&redseat_crypto::derive_key("other"), &iv, &[1u8; 100]);
        let fake = FakeTransport::new(move |request| Ok(serve_ranges(&data, request)));
        let error = library(fake)
            .open_encrypted_media(&media(&iv, 112))
            .await
            .unwrap_err();
        assert_eq!(error.kind(), crate::ErrorKind::Crypto);
    }

    // --- The second version

    use crate::test_support::vault::{Vault, infos_of, ring};

    fn bytes(size: usize) -> Vec<u8> {
        (0..size).map(|i| (i * 7 % 251) as u8).collect()
    }

    #[tokio::test]
    async fn reads_any_range_of_a_file_of_the_second_version() {
        const CHUNK: usize = 65_536;
        let ring = ring(false);
        let vault = Vault::new(&ring);
        for size in [0, 1, CHUNK - 1, CHUNK, CHUNK + 1, 3 * CHUNK + 10] {
            let plain = bytes(size);
            let infos = infos_of("a.mp4", &plain, Default::default());
            let media = vault.add(&ring, &infos, &plain).await;
            let (api, fake) = vault.api(&ring);
            let reader = api.open_encrypted_media(&media).await.unwrap();
            assert_eq!(reader.len(), size as u64);
            for (offset, len) in [
                (0, 5),
                (0, size),
                (CHUNK - 2, 4),
                (CHUNK, CHUNK),
                (CHUNK / 2, 2 * CHUNK),
                (size.saturating_sub(3), 10),
                (size, 10),
            ] {
                let got = reader.read_at(offset as u64, len).await.unwrap();
                let end = (offset + len).min(size);
                let expected = plain.get(offset..end).unwrap_or_default();
                assert_eq!(got, expected, "size {size}, read {offset}+{len}");
            }
            // Read on by a player, a chunk is asked once.
            let before = fake.requests().len();
            for offset in (0..size.min(60_000)).step_by(5000) {
                reader.read_at(offset as u64, 1000).await.unwrap();
            }
            assert!(fake.requests().len() <= before + 1, "size {size}");
        }
    }

    #[tokio::test]
    async fn a_file_cut_changed_or_of_another_media_is_refused() {
        let ring = ring(false);
        let vault = Vault::new(&ring);
        let (one, two) = (bytes(200_000), bytes(100));
        let infos = infos_of("one", &one, Default::default());
        let first = vault.add(&ring, &infos, &one).await;
        let infos = infos_of("two", &two, Default::default());
        let second = vault.add(&ring, &infos, &two).await;
        let (api, _) = vault.api(&ring);
        let whole = vault.state().files[&first.id].clone();
        let put = |data: Vec<u8>| vault.state().files.insert(first.id.clone(), data);

        let mut changed = whole.clone();
        changed[70_000] ^= 1;
        put(changed);
        let reader = api.open_encrypted_media(&first).await.unwrap();
        assert!(reader.read_at(0, 10).await.is_ok());
        let error = reader.read_at(65_536, 10).await.unwrap_err();
        assert_eq!(error.kind(), crate::ErrorKind::Crypto, "{error}");

        // Cut between two chunks, or anywhere.
        let chunk = 65_536 + 16;
        let header = whole.len() - 200_000 - 4 * 16;
        for cut in [header, header + chunk, header + 2 * chunk, whole.len() - 1] {
            put(whole[..cut].to_vec());
            assert!(api.open_encrypted_media(&first).await.is_err(), "{cut}");
        }
        let other = vault.state().files[&second.id].clone();
        put(other);
        assert!(api.open_encrypted_media(&first).await.is_err());
        // Nor is one of the first version taken for it.
        let key = redseat_crypto::derive_key("secret");
        put(encrypted_data(&key, &[1; 16], &one));
        assert!(api.open_encrypted_media(&first).await.is_err());
        put(whole);
        assert!(api.open_encrypted_media(&first).await.is_ok());
    }

    #[cfg(all(feature = "app", feature = "mirror"))]
    #[tokio::test]
    async fn reads_a_downloaded_file_of_the_second_version_until_locked() {
        let ring = ring(false);
        let vault = Vault::new(&ring);
        let plain = bytes(100_000);
        let infos = infos_of("a", &plain, Default::default());
        let media = vault.add(&ring, &infos, &plain).await;
        let dir = crate::mirror::tests::TempDir::new();
        let path = dir.0.join("file.enc");
        std::fs::write(&path, &vault.state().files[&media.id]).unwrap();
        let (api, _) = vault.api(&ring);
        let open = async |media: &str| {
            let form = MediaForm::Second(media.to_owned());
            let runtime = tokio::runtime::Handle::current();
            EncryptedMediaReader::open_file(path.clone(), runtime, api.keys().clone(), form).await
        };
        assert!(open("another").await.is_err());
        let reader = open(&media.id).await.unwrap();
        assert_eq!(reader.read_at(0, 100_000).await.unwrap(), plain);
        api.clear_passphrase();
        let error = reader.read_at(0, 10).await.unwrap_err();
        assert_eq!(error.kind(), crate::ErrorKind::PassphraseRequired);
    }
}
