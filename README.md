# redseat-api

Rust client for [Redseat](https://github.com/neckaros/redseat_rust) media servers. Work in progress.

```rust
let cloud = CloudClient::http()?;
let session = cloud.sign_in_with_google_id_token(&google_id_token).await?;
let servers = cloud.list_servers(&session.token).await?;
let client = RedseatClient::connect_http(&servers[0], cloud, &session.token, Default::default()).await?;
let server = ServerApi::new(client);
let libraries = server.get_libraries().await?;
let page = server.library(libraries[0].clone())
    .get_medias_page(&MediaQuery { limit: Some(10), ..Default::default() })
    .await?;
```

A media's file: `library.get_media(&media, &MediaFileQuery::default())` downloads it whole (decrypted in an encrypted library), and `library.media_url(&media.id, ...)` gives its URL with a server token, for a video player that streams it with range requests. In an encrypted library, `library.open_encrypted_media(&media)` reads its plaintext by ranges (`read_at`), decrypting only what is read.

Lists for a sync: `get_tags`, `get_people`, `get_series`, `get_movies`, `get_episodes` and `get_books` take the server's queries; with `after`, only what was modified strictly after it comes back, paged with `limit` and `offset`. `get_deleted` lists deletions the same way.

The other calls of a library, and of a server (`ping`, `get_history`):

| | Calls |
|---|---|
| Tags | `get_tag`, `create_tag`, `update_tag` (rename, move, alternative names, external ids), `merge_tag`, `remove_tag` |
| People | `get_person`, `create_person`, `update_person`, `remove_person`, `merge_people`, `get_movie_people`, `get_serie_people`, `get_book_people` |
| Series | `create_serie`, `update_serie`, `remove_serie`, `set_episode_watched`, `set_episode_progress`, `add_searched_episode_media`, `add_searched_episode_media_in_background` |
| Movies | `create_movie`, `update_movie`, `remove_movie`, `set_movie_watched`, `set_movie_progress`, `add_searched_movie_media`, `add_searched_movie_media_in_background` |
| Books | `get_book`, `create_book`, `update_book`, `remove_book`, `set_book_watched`, `update_book_poster` |
| Medias | `get_media_metadata`, `get_media_by_hash`, `update_media`, `set_media_progress`, `remove_medias`, `media_share_url`, `media_public_url`, `download_medias`, `download_medias_in_background` |
| The user's ratings and progress | `get_ratings`, `set_rating`, `get_progresses` |
| Channels | `get_channels`, `get_channel`, `add_tag_to_channel`, `remove_tag_from_channel`, `channel_stream_url`, `channel_hls_url`, `stop_channel_hls` |
| Images | `get_serie_image`, `get_episode_image`, `get_movie_image`, `get_book_image`, `get_person_image`, `get_channel_image` (bytes), `channel_image_url` |
| Requests through plugins | `process_request`, `process_request_bytes`, `check_request_permanent`, `add_request`, `request_share_url`, `request_public_url`, `request_share_stream_url` (a processed request, as it is); `process_request_answer` tells a source only the server can read (`ProcessedRequest::ServerOnly`) |
| Searches through plugins, as streams | `search_movies_stream`, `search_series_stream`, `search_books_stream`, `search_people_stream` (metadata), `search_movie_medias_stream`, `search_episode_medias_stream`, `search_book_medias_stream` (files) |

A search stream gives what each source (plugin) found as it answers, and ends when all did:

```rust
use futures_util::StreamExt;

let lookup = RsLookupMovie { name: Some("Alien".into()), ..Default::default() };
let mut results = library.search_movies_stream(&lookup, &[]).await?;
while let Some(group) = results.next().await {
    let group = group?; // SearchResultGroup: source_name, data.results, data.next_page_key
}
```

Ids, flags and dates are plain arguments; items to create (`TagForAdd`, `PersonForAdd`), their changes (`TagForUpdate`, `MediaForUpdate`...), image options (`ImageRequestOptions`) and requests (`RsRequest`, `RsGroupDownload`, in `redseat_api::rs_plugin_common_interfaces::request`) are the server's types.

Coming from the TypeScript client `@redseat/api`, where a call has no method of the same name here:

| TypeScript | Rust |
|---|---|
| `setKey(passphrase)` | `library.set_passphrase(passphrase)`; `clear_passphrase()` forgets it |
| `decryptMedia(passphrase, data, iv)` | `library.decrypt_thumb(&media, &data)` once the passphrase is set, or `crypto::decrypt_buffer(&crypto::derive_key(passphrase), &iv, &data)` |
| `encryptText(passphrase, text)` | `crypto::encrypt_text(&crypto::derive_text_key(passphrase), text)` |
| `decryptText(passphrase, text)` | `crypto::decrypt_text(&crypto::derive_text_key(passphrase), text)` |
| `renameTag`, `tagChangeParent`, `tagAddAlt`, `tagRemoveAlt`, `tagAddOtherId`, `tagRemoveOtherId` | `update_tag` with the matching field of `TagForUpdate` |
| `getAllEpisodes(query)` | `get_episodes`, paged with `limit` and `offset` |
| `mediaUpdateProgress` | `set_media_progress` |
| `uploadGroup(download, { spawn })` | `download_medias`, or `download_medias_in_background` with `spawn` |
| `uploadMedia(file, options)` | `upload_media(&info, UploadFile, progress)`, the file streamed; an app's queue (hash first, encrypted libraries, links): `app::uploads::Uploads::send_files` and `add_link` |
| `processRequestBlob` | `process_request_bytes` |
| `getMediaShareUrl`, `getRequestShareUrl` | `media_share_url`, `request_share_url`; to send, `media_public_url`, `request_public_url` |
| `getChannelStreamUrl`, `getChannelHlsUrl`, `getChannelImageUrl` | `channel_stream_url`, `channel_hls_url`, `channel_image_url` (`AuthorizedUrl`: the token is apart from the URL) |
| `client.get('/libraries/:id/<kind>/:id/image?...')` | `get_serie_image`, `get_movie_image`... with `ImageRequestOptions` |
| `client.getFullUrl(path)` with `getValidAuthToken()` | `client.authorized_url(path, &[])` |

## Calls from a host that sends requests itself

Each call also comes without its I/O, for a host that cannot run the async client (a WebAssembly module that may not block or run async code, a binding to another language): a `Call<T>` holds the `Request` to send and reads its `Response` into the typed result. `server::calls`, `library::calls` (the library id first) and `cloud::calls` build them; the async methods are these same calls run by `RedseatClient::run` and `CloudClient::run`. They need no feature, on every target.

```rust
use redseat_api::library::calls;

let call = calls::get_tags(&library_id, &TagQuery::default())?;
// The async client: the token is added and refreshed for you.
let tags = client.run(call).await?;

// A host that sends the request itself: add the server token, send, read the answer.
let call = calls::get_tags(&library_id, &TagQuery::default())?;
let request = call.request.clone().bearer(&token.token); // path relative to the server
let response = send(request);                            // the host's own HTTP: status, body
let tags = call.parse(response)?;                        // any status: 401 is ErrorKind::Unauthorized
```

- Requests to a server carry no token. A host gets one with `cloud::calls::fetch_server_token`, asks for a new one when `ServerToken::expires_within(now, margin)` says so, and after a refusal (`ErrorKind::Unauthorized`) sends the request once more with a new token: `parse` reads the second answer too. `Request`'s `Debug` hides the `Authorization` header.
- The cloud sign-in is two requests: `cloud::calls::sign_in_with_google_id_token` exchanges the Google ID token, and its answer is the second call, which reads the new session back.
- Files come as the server sends them: in an encrypted library, decrypt a thumbnail (`get_thumb_raw`) or a file (`get_media_file`) with `library::decrypt_media_data`.
- Async only: the URLs with a token (`media_url`, `channel_*_url`) and the share URLs (they need the transport's base URL), `set_passphrase` (several requests and a check), `get_thumb` and `get_media` (a call then the decryption), reading encrypted media by ranges, the event and search streams, the mirror and the Google desktop sign-in.

## Mirror (features `mirror` and `sqlite`)

A local copy of a server's libraries, kept in sync in the background and read at once, offline too, like the Redseat phone app does.

- `mirror` is the sync engine and its storage traits: `MirrorStore` (the items), `ThumbStore` (thumbnail bytes) and `Runtime` (tasks and timers). An app can store the copy anywhere (the host's SQLite, IndexedDB...) with `Mirror::with_parts`.
- `sqlite` adds ours: `SqliteStore` (bundled SQLite), `Mirror::open` and `ServerCopy::open`. Leave it out when the app links its own SQLite, so one build never carries two.

```rust
use redseat_api::mirror::{Mirror, MirrorEvent, MirrorOptions};

let mut options = MirrorOptions::new(data_dir.join(&server_id).join("mirror.db"));
options.thumbs_limit = 2 * 1024 * 1024 * 1024; // thumbnail cache: 2 GB
let mirror = Mirror::open(options).await?;      // reads work now, offline too

mirror.connect(server);                          // ServerApi: sync every library, live events
mirror.set_priority(Some(&library_id));          // the library on screen syncs first

let mut events = mirror.subscribe();             // Changed { library, changes }, Sync { .. }, ...
let count = mirror.count_medias(&library_id, &MediaQuery::default()).await?;
let medias = mirror.medias_at(&library_id, &MediaQuery::default(), 0, 100).await?;
let thumb = mirror.thumb(&library_id, &medias[0].item).await?; // disk cache, fetched once

mirror.disconnect();                             // sign-out: stop syncing, keep the data
```

- Everything per library: medias, tags, people, series, movies, episodes and books, with their relations, and the library list. One file per server, at the path the app gives; thumbnails go in a `thumbs` folder next to it.
- The first sync is full; later ones fetch what changed since the last one (with a 1 ms overlap) and apply the deletions. Live events are applied as they come, and a reconnection catches up. A lost sync state means one full repair.
- Encrypted libraries are stored as the server sends them; `set_passphrase` then decrypts thumbnails on read. They stay encrypted on disk. `forget_passphrase` locks a library again, at once for every handle and open reader. A library with a keyring (the second version of the format) opens offline, hides what is known of its medias from the server, and its map is made on the device: `docs/ENCRYPTION.md`.
- `album_page` keeps the album pages read in the thumbnail cache, to read them again offline. `clear_library_images` empties the cache of one library; `reread_library` reads a library again from the server at the next sync, and keeps the user's changes not sent yet.
- Hidden libraries (a per-user preference on the server) are kept with `hidden` set; `set_library_hidden` hides or shows one again, on the server then in the local copy.
- `Mirror::open` is for native targets: SQLite, thumbnail files and tokio. `Mirror::with_parts` takes the app's own `MirrorStore` (items), `ThumbStore` (thumbnail bytes) and `Runtime` (background tasks and timers), for another runtime or for `wasm32-unknown-unknown`. This crate has no web implementation of them yet.

## App state (feature `app`)

The state every Redseat app shows, so each app (GPUI on desktop, Exact, native mobile apps through bindings) only draws it. Apps read it, and read it again when a `Change` says it changed. `app` alone is `account`, `details`, `text`, `tracks` and `TokenStore`, with no other dependency; `ServerCopy` comes with `mirror` (and `ServerCopy::open` with `sqlite`).

```rust
use redseat_api::app::{Change, Reach, ServerCopy, grid_query};

let copy = ServerCopy::open(MirrorOptions::new(path), |change: &Change| {
    /* hand it to the UI thread */
}).await?; // on tokio; `copy` is a cheap handle, clone it for each screen
copy.connect(async move { RedseatClient::connect_http(&server, cloud, token, Default::default()).await.map(ServerApi::new) });

let libraries = copy.libraries().await?;        // sidebar order: by type, then name
copy.focus(Some(&library_id));                   // the library on screen syncs first
let view = copy.library(&library_id).await?;     // count, revision, sync progress
let medias = copy.medias(&library_id, &grid_query(), 0, 200).await?; // newest first
match copy.reach() { Reach::Offline { retry: true, .. } => { /* Retry: connect again */ } _ => {} }
```

- `ServerCopy`: a server through its mirror. The connection runs in the background (`reach`: connecting, connected, offline with or without a Retry). `focus` says which library the person looks at (it syncs first); reads never change it, so several screens can show several libraries. `library` gives a `LibraryView`: while the library syncs its count and revision hold still, so the grid does not jump; a new revision (sync ended, count changed, events missed) means reading the medias again; a first copy or a sync of more than 500 medias shows its progress instead (`copying`). `renew_base` gets a new token after a download's 401. Reads, all from the copy: `medias` and `count` with a `MediaQuery` (`grid_query()` is the grid's: newest first), `media`, the lists (`people`, `tags`, `series`, `episodes`, `movies`, `books`), one item by id (`person`, `tag`, `serie`, `episode`, `movie`, `book`), and `related(library, media)`: a zoomed media's people, tags, series with the episode, movies and books in one call. Also `names` (people and tags for the details), `base` and `locate` (where files are downloaded, the token apart; `locate(.., fresh: true)` gets a new token after a refusal), `sync_summary` (a status bar's words).
- `Change`: `Server` (library list, connection, address and token), `Library { library, items }` (its count or sync, and the ids of each kind that changed), `All` (changes were missed). Told on the runtime's threads, grouped over 250 ms. `items` maps each kind to `Ids::Listed` (the net added, updated and removed ids over the burst) or `Ids::Many` (more than `MAX_IDS`, 1000: read them all again); it is empty when only the sync moved on. A grid can patch its cells from them (`ServerCopy::media` reads one): an updated media keeps its place unless its date changed, an added or removed one moves those after it. Each view picks the kinds it shows: `change.ids(SyncKind::People)` gives the people that changed (`None` when none did, `Ids::Many` after `All`), `change.touches(kind)` whether any may have.
- `account`: the user's account (`Account`, a cheap handle). Its actions are async methods the app awaits on its own executor: `restore` (the saved token checked with the cloud; unreachable with the user known from the last run, `Remembered`, which the app keeps: signed in offline on the servers last listed, `reconnect` tries again), `sign_in_google` (feature `desktop-auth`: the browser, then the cloud), `sign_in_with_id_token` (a Google ID token the host got itself), `cancel`, `sign_out` (at once; gives the revocation to run), `reload_servers`. The app reads `phase` (`Restoring`, `Out` with a notice or an error, `Starting`, `Google` with its URL, `Exchanging`, `In` with the session and whether offline, `Failed`) and `servers` (`Listed`, with `stale` when they are the last ones known) again when its listener is told an `AccountChange`. `token_source` gives the server connections their tokens (`RedseatClient::connect_http_with`), following the session.
- `TokenStore`: the cloud session token between runs, with `MemoryTokenStore`, `FileTokenStore` (native, a portable app's) and `KeyringTokenStore` (feature `keyring`: Windows Credential Manager, the Keychain; each app keeps its own service name).
- `catalog`: a movies or shows library as the TV app shows it, from the copy. `CombinedHome` gives the home (featured titles, then shelves: Continue Watching or Up Next, Coming Next, On Deck, Recently Added, Unwatched, Top Rated, genres) of one library, or of several of several servers together (`LibrarySource`: a server, a library and its copy; `HomeKind`: the home, the Movies page, the Shows page), and their All grid; `ServerCopy::titles` / `titles_page` give one library's All grid, sorted and filtered (`TitlePage`: a page of tiles and the total); a library that fails to read is left out, so the others still show. Each shelf reads only the few titles it shows, with small SQLite queries: no library is held in memory, so call again on each change. `movie_page` and `show_page` give a title's page (a movie's and each episode's `runtime` in minutes, with no file too); `ServerCopy::catalog` still reads a library whole for a text search and its suggestions (`Catalog::search`, `suggestions`). `Catalog::titles` and `CombinedCatalog` are deprecated.
- `details` (a media's details as rows) and `text` (durations, sizes, initials, the sync's progress, cloud errors).
- `filter` and `timeline`: a photo grid's order and filters as the user sets them (people, tags asked or left out, dates, sizes, durations, video codec...), their tokens and the query they make; and the months of a grid sorted by a date, for a fast scroller (`ServerCopy::timeline`: a place of the track to a media and back, and what it says, "Aug 2023").
- `rows`: for a grid whose cells have the shape of their media, rows of one height that fill the width (`MediaRows`, from `ServerCopy::shapes`). A grid of square cells needs none of it.
- `tracks`: a video's audio and subtitle tracks, from what a player engine says of them (`TrackDetails`): their labels ("English · Dolby Digital Plus 5.1", "French (Forced)") and the ones to play first (`choose_audio`, `choose_subtitle`: the original language's audio, subtitles in the viewer's language, forced only when the audio is in it), following the viewer's earlier picks (`TrackChoice`).
- `downloads` (native): movie and episode files kept offline (`Downloads::open`, or `Downloads::open_native` on mobile to hand byte transfers to iOS `URLSession` / Android `WorkManager` while keeping the queue, progress, pause/resume, retries, page and on-the-fly encrypted playback shared; a long queue is all given to the system, and goes on with the app closed) and saved copies (`save_copy`). A storage limit and Wi-Fi only (`set_settings`, `storage`), and files another version of the app downloaded moved in without downloading them again (`take_over`).
- `photo_backup` (native): the device's photos and videos sent to the photo libraries the user turns on (`PhotoBackup::open`, or `open_native` to hand the transfers to the system), with a queue kept across restarts, retries, which photo is which media, and the photos whose media was deleted, to ask about. The app gives the photos (`DevicePhotos`).
- `edit`, `books` and `person`: the forms of a movie, a show, a book, a person and a tag, and `suggest`: what an item found online would change in one of them, field by field (`changes`), and the fields the user picks taken over (`apply`). `edit::serie_type_choices` lists a show's types; `details::title_access` tells who may edit or delete a title.
- `lookup`: new movies, shows, books and people found online by the server's plugins (`Lookup`), by name or from a person, a genre or a series (`search_related`); `found_title` gives a movie or a show found, whole, before it is added.
- `sources`: a movie's or an episode's files found online by the server's plugins (`Sources`), grouped by source and ranked best first (the viewer's order of quality classes, some turned off: `set_quality`), each one played at once or added to the library (a source only the server can read, or a link a player cannot open such as a magnet link, is added: the server downloads it); or Play Best and Add Best (`play_best`, `add_best`, `cancel_best`), which wait for every source to answer and try them from best to worst until one streams or is added (`SourcesView::best_run`). A person's medias found online too, kept by the server for a while (`SourceGroup::checked`, `refresh`).
- `epub` (feature `epub`, native only): what an EPUB says of its book (`read_epub`: title, authors, series and place, ISBN, cover...) and, with `mirror`, `epub_import`: that file imported as a new book. `EpubForm` is what the user corrects, with suggestions from the library's metadata sources; `EpubImport::import` sends the file, finds or creates its authors and series, creates the book and links it all, and goes on from what was done when it is tried again.
- `photos` (feature `photos`, native only; `heic` and `avif` add those formats): a photo decoder the apps share (`decode`: bytes to RGBA or BGRA pixels, EXIF orientation applied, Display P3 turned to sRGB, huge photos scaled down; `encode_jpeg`, `resize`, header helpers) and, with `mirror`, `FullPhotos`: the viewers' full-size photos kept on disk across servers, bounded by size, the shown one downloaded first, kept as sent (`StoreMode::Original`) or turned into a JPEG any image view reads (`StoreMode::Displayable`).
- `photo_edit` (feature `photo-edit`, native only): editing a photo: crop, straighten, turn and flip, light and colours, looks, layers (drawings, shapes, texts, images; blur and mosaic), a border, undo and redo, all kept as data (`PhotoDoc`, `Editor`), the tools, the selection and the gestures (`EditSession`), drawn at any size (`Renderer`) and added beside its original as a new photo (`EditedPhoto::add_beside`).
- Builds on every target, `wasm32-unknown-unknown` included without `wasm-bindgen`: `ServerCopy::with_mirror` takes the app's own mirror and runtime (`photos` is left out there).

Desktop apps can get the Google ID token with `google::GoogleSignIn` (browser sign-in with a loopback redirect and PKCE). See `examples/sign_in.rs`.

- Data types are the server's own, from [`rs-plugin-common-interfaces`](https://crates.io/crates/rs-plugin-common-interfaces) (`redseat_api::types`).
- Encrypted libraries use the server's own implementation, from [`redseat-crypto`](https://crates.io/crates/redseat-crypto) (`redseat_api::crypto`).
- Builds for `wasm32-unknown-unknown`. UniFFI and wasm-bindgen bindings are planned.
- On wasm, the feature `js` (implied by `http`) takes the clock and random numbers from the browser, through `wasm-bindgen`. Without it (`default-features = false`, with or without `mirror`), nothing brings `wasm-bindgen`, for a host that refuses its imports (Expo's Exact). The host then gives both: the random numbers through a getrandom backend (build with `--cfg getrandom_backend="custom"`, see the [getrandom docs](https://docs.rs/getrandom/0.3/#custom-backend)), and the clock with `redseat_api::set_clock(now_ms)`, once at start. Without a clock the time is 0: a server token is refreshed only after a 401, and the mirror's repair sync removes no stale items and reports `Synced(0)`.

Licensed under MIT or Apache-2.0, at your option.
