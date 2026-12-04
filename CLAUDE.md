# REDSEAT-API

Rust client library for Redseat media servers. Rust counterpart of the TypeScript packages `@redseat/api`, `@redseat/api-http` and `@redseat/api-webrtc` (in `C:\Devs\redseat-svelte\packages`, read them with `git show HEAD:packages/...` if the working copy is empty).

Used by `C:\Devs\redseat_gpui` (desktop app) and meant to be embedded in other apps.

## Design decisions

- **One crate, cargo features per transport.** A core client (`RedseatClient`, `ServerApi`, `LibraryApi`, like the TS) talks through a `Transport` trait. HTTP + SSE is the first transport, behind a feature; WebRTC can come later the same way.
- **No hand-written API types.** Data types come from `rs-plugin-common-interfaces` (`crate::types`), the crate the server itself uses. A type the client needs that is still private to the server (`redseat_rust/src/domain` or `src/model`) is moved to that shared crate, not copied here.
- **Crypto is shared too.** Encrypted libraries use `redseat-crypto` (`crate::crypto`), the implementation the server uses. Never reimplement encryption here.
- **No UI or runtime ties.** No GPUI dependency. Async API; the app owns the runtime (the GPUI app runs tokio on a background thread).
- **Future bindings.** UniFFI (Swift, Kotlin, Python, React Native) and wasm-bindgen (web) wrappers are a future target. Keep the public API to plain data and async functions, and keep the wasm checks below passing. Without the `js` feature (which `http` implies), nothing may bring `wasm-bindgen`: the host (Expo's Exact) gives the clock (`set_clock`) and the random numbers (`getrandom_backend="custom"`).

## Dependencies

`rs-plugin-common-interfaces` and `redseat-crypto` come from crates.io. Their sources are in `C:\Devs\redseat-interfaces`. To change one, publish a new version there, or use a temporary `[patch.crates-io]` path override while developing and remove it before merging.

## Structure

| Module | Port of | What |
|--------|---------|------|
| `transport` | `api/src/transport.ts` | `Transport` trait, `Request`/`Response`, raw events |
| `error` | `RedseatErrorKind` | One `Error` enum, `ErrorKind`, `Error::from_status` |
| `cloud` | mobile `core/src/services/auth.ts`, `api-http/src/control-plane.ts` | Cloud sign-in (better-auth), session, server list, server token. Cloud types (`CloudServer`, `ServerToken`...) live here |
| `call` | none | `Call<T>`: one request and the reader of its answer, without I/O. See "Calls without I/O" below |
| `client` | `api/src/client.ts` | `RedseatClient`: auth header, token refresh before expiry and after a 401, typed `/sse` stream |
| `server`, `library` | `api/src/server.ts`, `api/src/library.ts` | `ServerApi`, `LibraryApi`: libraries (`ServerLibraryForRead`), medias pages and count, thumbnails, passphrase, hiding a library for the user (`set_library_hidden`), whole media files (`get_media`), stream URLs for players (`media_url`), lists with `after` for a sync (tags, people, series, movies, episodes, books) and deletions (`get_deleted`). Plus the calls the gallery apps use, see "Calls" below |
| `encrypted` | none (the TS client downloads encrypted files whole) | `EncryptedMediaReader`: the plaintext of an encrypted media by ranges, decrypting only the CBC blocks read |
| `events` | `api/src/sse-types.ts` | `ServerEvent`, server event names |
| `sse` | `api-http/src/sse-fetch.ts` | SSE parsing, transport-neutral |
| `direct` | `api-http/src/direct.ts` | Server address candidates and probing |
| `http` (feature `http`) | `api-http/src/http-transport.ts`, `client.ts` | reqwest + rustls transport, `connect` picks the address |
| `google` (feature `desktop-auth`, native only) | none | Google sign-in in the browser: loopback redirect, PKCE |
| `mirror` (features `mirror`, `sqlite`) | phone app `redseat-gallery/packages/core/src/services/sync.ts`, `sse-sync.ts`, `db/migrations.ts` | Local copy of a server's libraries: background sync with a priority library, live events, local reads, thumbnail disk cache. `mirror` is the engine and the storage traits; `sqlite` adds `SqliteStore`, `Mirror::open` and `ServerCopy::open` (native). Without `sqlite`, the app gives the storage (`Mirror::with_parts`); tests that use the fake server need `sqlite`. See "Mirror" below |
| `app` (feature `app`) | `redseat-exact/data/src` (`grid.rs`, `session.rs`, `viewer.rs`) and `redseat_gpui` (`workspace.rs`, `photo_grid.rs`, `viewer/details.rs`) | The state every app shows: `ServerCopy` (a server through its mirror: background connection, `Reach`, sidebar order, `LibraryView` held still while syncing, grid order, names, file locations, changes grouped over 250 ms to a listener closure, `focus`; a `Clone` handle), `TokenStore`, `details` rows, `filter` (a grid's order and filters, their tokens, their query), `catalog` (a movies or TV shows library as a TV app shows it), `text` (what screens say). See "App state" below |

Media files: `media_url` gives a URL and the server token (`AuthorizedUrl`) for players that stream with HTTP range requests; it needs a transport with `Transport::http_base_url`. In an encrypted (`crypt`) library the server sends the file after its header and thumb: fetch it whole with `get_media`, which decrypts it, or read it by ranges with `open_encrypted_media` (servers with range support for encrypted files, redseat_rust #75).

Features: `http` and `desktop-auth` are default; `js` gives, on wasm32, the browser's clock (`web-time`) and random numbers (`redseat-crypto/wasm_js`), both through `wasm-bindgen`, and `http` implies it (no effect on native, where the clock is `std`); `open-browser` adds `google::open_browser`; `mirror` adds the local copy (on native targets with rusqlite `bundled`, the version Expo's Exact host links, 0.41, since a build links one SQLite: change it when Exact's changes). Library code never unwraps (`deny(clippy::unwrap_used...)`).

## Calls

`ServerApi` and `LibraryApi` port the calls that the gallery apps use (`C:\Devs\redseat-gallery`: `apps/phone`, `apps/tv`, `packages/core`), not all of the TypeScript client. The server (`C:\Devs\redseat_rust\src\routes`) is the reference for a path, a body or an answer, not the TypeScript client: they differ in places (`mediaUpdate` answers one media, `POST /people/merge` reads `sourcePersonId` and `targetPersonId`).

- **Arguments**: ids, flags and dates are plain arguments (`remove_serie(id, delete_medias)`), as in `set_library_hidden`. Items to create (`TagForAdd`, `PersonForAdd`), their changes (`TagForUpdate`, `PersonForUpdate`, `SerieForUpdate`, `MovieForUpdate`, `BookForUpdate`, `MediaForUpdate`), list queries and requests (`RsRequest`, `RsGroupDownload`) are the shared types. A call whose type is still private to the server waits for it in the shared crate.
- **Server**: `ping`, `get_history`.
- **Tags**: `create_tag`, `update_tag` (one call for the TS `renameTag`, `tagChangeParent`, `tagAddAlt`...), `merge_tag`, `remove_tag`.
- **People**: `get_person`, `create_person`, `update_person`, `remove_person`, `merge_people`, `get_movie_people`, `get_serie_people`, `get_book_people`.
- **Series**: `create_serie`, `update_serie`, `remove_serie`, `set_episode_watched`, `set_episode_progress`, `add_searched_episode_media`.
- **Movies**: `create_movie`, `update_movie`, `remove_movie`, `set_movie_watched`, `set_movie_progress`, `add_searched_movie_media`.
- **Books**: `get_book`, `create_book`, `update_book`, `remove_book`, `set_book_watched`, `update_book_poster`.
- **Medias**: `get_media_metadata`, `get_media_by_hash`, `update_media`, `set_media_progress`, `remove_medias`, `media_share_url`, `download_medias`, `download_medias_in_background`.
- **Channels**: `get_channels`, `add_tag_to_channel`, `remove_tag_from_channel`, `channel_stream_url`, `channel_hls_url`, `stop_channel_hls`.
- **Images**: `get_serie_image`, `get_episode_image`, `get_movie_image`, `get_book_image`, `get_person_image`, `get_channel_image` give the bytes; `channel_image_url` gives a URL and its token. They take the server's `ImageRequestOptions` (`size`, `type`, `defaulting`). A `Custom` size or type is refused: the server cannot read one from a query. The gallery's `v` parameter is not sent: the server does not read it, it only keys an HTTP cache.
- **Requests through plugins**: `process_request`, `process_request_bytes`, `check_request_permanent`, `add_request`, `request_share_url`.
- **Encryption helpers of the TS client** (`encryptText`, `decryptText`, `decryptMedia`): `redseat-crypto` has them (`crypto::encrypt_text` with `derive_text_key`, `crypto::decrypt_buffer`); nothing is added here.
- **Image uploads** (`update_book_poster`) go as a `multipart/form-data` body built in memory and sent as `Body::Bytes` (`multipart_file` in `library.rs`): the transport knows nothing of multipart. A test reads it back with `multer`, the server's parser.
- **Search streams**: `search_movies_stream`, `search_series_stream`, `search_books_stream`, `search_people_stream` (metadata: a `SearchStream<SearchResultGroup>`) and `search_movie_medias_stream`, `search_episode_medias_stream`, `search_book_medias_stream` (files: a `SearchStream<SseLookupSearchEvent>`). The server asks several plugins and sends each one's results in a `results` event; the stream ends when the server closes it (there is no end event), and dropping it stops the search. `search_stream` in `library.rs` builds them on `RedseatClient::subscribe_raw`, like `subscribe_events`. A metadata search takes the shared lookup type of its kind (`RsLookupMovie`, `RsLookupSerie`, `RsLookupBook`, `RsLookupPerson`): its name and page key go as query parameters, and its `people`, `series` and `tags` as JSON in `filters`, as the server reads them. The server reads no `ids` from these routes, except the ISBN-13 of a book.
- **Not ported yet**, used by the gallery: media uploads (`POST /medias` with a file: the transport has no streamed body or progress yet).

## Calls without I/O

Every one-request call is written once, as a builder in a `calls` module (`server::calls`, `library::calls` with the library id first, `cloud::calls`) that returns a `Call<T>`: the `Request` and a pure reader of the `Response`. The async method is `self.client.run(calls::name(...)?)`. A host that sends requests itself (Exact on the web, where the WebAssembly module can only hand over a request and read the reply later; a UniFFI binding) sends `call.request` with `Request::bearer(token)` and reads the answer with `call.parse(response)`, which maps a non-2xx status like the transports do (`Error::from_status`).

- A new call: add its builder to the `calls` module, then the async method as a one-line wrapper. Do not build a request in the async method.
- Built requests to a server carry no token: `RedseatClient` adds it, refreshes it before expiry (`ServerToken::expires_within`) and retries once after a 401. `parse` takes `&self`, so a host can read the retried answer with the same call. Cloud calls carry the session token they are given.
- Several requests in a row: the reader of the first step gives the next `Call` (`cloud::calls::sign_in_with_google_id_token` is a `Call<Call<CloudSession>>`). Calls that need the transport's base URL (token URLs, share URLs), a key (`get_thumb`, `get_media`), several requests (`set_passphrase`), ranges or a stream stay async-only.
- `call.rs`, the builders and their readers must build on `wasm32-unknown-unknown` without features (with `--cfg getrandom_backend="custom"`, and no `wasm-bindgen`).

## Mirror

`Mirror` keeps one server's libraries in a SQLite file the app chooses (one per server), with the thumbnails in `thumbs/` next to it.

- **Files**: `mod.rs` (public API, scheduler, connection loop), `sync.rs` (sync of one library, live events, thumbnail fetch), `sqlite.rs` (schema, migrations, queries), `store.rs` (`MirrorStore` trait: storage is swappable, an IndexedDB backend can come later), `thumbs.rs` (`ThumbStore` trait for thumbnail bytes, `ThumbDir`: files), `runtime.rs` (`Runtime` trait: background tasks and timers, `TokioRuntime`), `tests.rs` (a fake server in memory).
- **Parts**: `Mirror::open` (native) is SQLite + `ThumbDir` + `TokioRuntime`. `Mirror::with_parts` takes a `MirrorParts` (`MirrorStore`, `ThumbStore`, `Runtime`) and builds on every target. The engine (`mod.rs`, `sync.rs`) never starts a task, waits or touches a file itself: it goes through the three traits, and uses tokio only for `tokio::sync` (channels and locks, which build for wasm). `sqlite.rs`, `ThumbDir`, `TokioRuntime`, `Mirror::open`, `with_store` and `delete_local_data` are native only. The wasm checks below fail when the engine uses a native API.
- **Schema** (`sqlite.rs`, version in `user_version`, migrations in `MIGRATIONS`): one table per kind (`medias`, `tags`, `people`, `series`, `movies`, `episodes`, `books`) with the columns queries need (library, id, name, dates, type, rating, size...) and `data`, the item as JSON of its shared type. A new server field needs no migration; a new filtered or sorted column does. Media relations also go in `media_tags`, `media_people`, `media_series`, `media_movies`, `media_books`. Plus `libraries`, `sync_state` (one JSON `SyncState` per library) and `thumbs` (size, version, last use). Each media sort has an index holding its whole `ORDER BY` (`media_order`: the sorted column, the id tie-break, then `type` for the type filter; two for the rating sort, whose `added` is DESC in both orders), so a page read by offset skips index entries and sorts nothing: a new sort or tie-break needs its index, checked by `every_sort_reads_its_index_without_sorting`.
- **Sync** (`sync.rs`): per library, kinds in `SyncKind::ALL` order. A kind without a watermark is fetched in full, then what was not fetched again is removed (rows carry the `generation` of the sync state). With a watermark, `after = watermark - 1 ms` (the server's `after` is strict). Medias page by `modified` with the server's page keys (`<modified>|<id>`), the others by `limit`/`offset`, deletions last (an item modified after its deletion date came back and is kept). Writes never replace a newer `modified` (a live event may have landed first).
- **Scheduling** (`mod.rs`): `connect` starts `concurrency` workers on a queue. `set_priority` moves a library to the front; a running sync finishes first. Each (re)connection of the event stream refreshes the library list and queues every library (the catch-up).
- **Encrypted libraries**: stored as sent; thumbnails stay encrypted on disk and are decrypted on read with the key from `set_passphrase` (checked on a cached thumbnail, else with the server). Their names stay encrypted in the store too: `ServerCopy` decrypts what it hands the apps (see "App state").
- **Artwork** (`Mirror::artwork`, `ItemImage::Movie`, `Serie` or `Episode`, an `ImageType` and an `ImageSize`): a movie's or series' poster, background or card, an episode's still, cached with the thumbnails under `<item>.<type>.<size>` (an episode: `episode.<id>.still.<size>`), versioned by `posterv`, `backgroundv` or `cardv.backgroundv` (an episode by its `modified`). Asked with `defaulting=true` like the TV app (the server falls back to another image), never for a person. `item_image` is its poster at thumb size, under the older keys below.
- **What the user watched** (`viewing.rs`): `watched`, `progress` and `progress_modified` of movies and episodes are per user, and changing them leaves `modified` alone: a sync from a watermark never brings them again. `Mirror::refresh_viewing` reads every movie (movies library) or episode (shows library) again with no watermark and writes those that differ; `set_movie_watched`, `set_movie_progress`, `set_episode_watched`, `set_episode_progress` call the server then patch the stored item. `file_links` tells which movies and episodes have a media (`media_movies`, `media_series` spans).
- **Portraits and posters** (`Mirror::item_image`, `ServerCopy::item_image`, `ItemImage::Person` or `Serie`): a person's or a series' small image (`size=thumb`), cached with the thumbnails (keys `person.<id>`, `serie.<id>`: media ids hold no dot), versioned by the item's `posterv`. At `posterv` 0 the server may make one on the first request (a person's best face, an external source) and then raises it, so it is asked once; a 404 is cached as an empty entry (`None`), not asked again until `posterv` rises. Offline, the cache answers.
- **Hidden libraries**: the list keeps them, with `hidden` set (the user's preference, from the server). `Mirror::set_library_hidden` calls `ServerApi::set_library_hidden` (`POST /users/me/hidelibrary` or `unhidelibrary`), then updates the stored library and sends `MirrorEvent::Libraries`: the server sends no event for it.
- Not mirrored: watch history, channels, the `watched`, `unwatched` and `view_progress` events (they carry history ids: `refresh_viewing` reads the values again instead), and the `media_progress` and `media_rating` events (per user; the medias the next sync brings carry the requesting user's values).

## App state

`app` holds what the apps (`redseat_gpui`, `redseat-exact`, later native mobile apps) would each rewrite: the state behind their screens, UI-free. An app reads it and reads it again when told a `Change`; it never gets pushed values or list diffs (grids read windows by position).

- **Files**: `server.rs` (`ServerCopy`, `LibraryView`, `Change`, `Reach`, sidebar order, file URLs), `server/tests.rs` (against the mirror's fake server, `mirror::tests`), `tokens.rs` (`TokenStore`), `details.rs`, `filter.rs`, `catalog.rs` (+ `catalog/tests.rs`), `text.rs`.
- **Catalog** (`catalog.rs`, the TV app's rules): `ServerCopy::catalog` reads a movies or shows library into a `Catalog`; `home()` gives the featured titles (unwatched and recent in turn, with a backdrop and a file, at most 6) and the shelves (Continue Watching: started in the last 10 days; Up Next for shows; Recently Added, Unwatched, Top Rated, then genre shelves from tags; 20 tiles each); `titles(sort, filter)` every title for a grid. `movie_page` and `show_page` give a page (meta line, facts, files or seasons and episodes, the next episode: the started one, else the first after the last watched, specials left out). Every Play is a `Play` (target, start in ms, label "Play", "Resume", "Play S1, E2"). `files` lists what plays (video medias by name), `set_watched`, `save_progress` and `record_playback` (watched past `WATCHED_AT`, 90 %) change what the user watched, `refresh_viewing` reads it again (see "What the user watched" above). Units: durations in minutes, progress in ms, dates in Unix ms.
- **What goes here**: state and wording two apps share, or that a new app would need. Not drawing, not platform APIs (credential stores, browsers, biometrics, decoding images): those stay in the apps, behind traits here when the state needs them (`TokenStore`).
- **Runtime**: no runtime of its own. `ServerCopy::open` (native) runs its background work on the tokio runtime it is called in (`impl Runtime for tokio::runtime::Handle`: spawns from any thread, and its timers can be awaited on any executor; built inside the runtime, never on the caller's thread). `SqliteStore` and `ThumbDir` keep the tokio runtime they were made in and run their blocking work there (`runtime::blocking`), so every read can be awaited from an app's own executor, outside tokio (test `reads_work_from_a_thread_outside_tokio`); `with_mirror` takes the app's `Runtime`. Same wasm rules as the mirror: it builds on `wasm32-unknown-unknown` without `wasm-bindgen`.
- **The library view** (`ServerCopy::library`): while a library syncs, its count and revision stay those last shown; a new revision (first read, sync ended, count changed) means the grid reads its medias again; a `Change::Library` that leaves the revision means medias changed in place. Each change carries the ids it touched, by kind (`MirrorEvent::Changed.changes` from the store's `apply`, merged over the burst by `ItemIds::merge`, `Ids::Many` past `MAX_IDS`); only what was written counts, not an item the copy already had newer. `copying` (a first copy, `Mirror::synced_once`, or a sync of more than `BIG_SYNC` medias) shows the sync's progress instead of the grid. `library` never sets the sync priority: `focus` does. The reads by id go through one store call, `MirrorStore::items_by_id` (several ids, in their order, the missing left out): `related` reads each kind a media links to with it, and an episode's id is `Episode::id` (`{serie}x{season}x{number}`). A sync start or missed events mark the held view (`Held::mark`), so the next read brings a new revision even when the mark lands during a read.
- **Encrypted names** (`reveal.rs`): in an encrypted library the server keeps names encrypted (`iv.data`, with the library's text key, `derive_text_key`). `Mirror::set_passphrase` keeps that key too (`Mirror::text_key`), and every item `ServerCopy` reads (`media`, `medias`, `related`, `people`, `tags`, `series`, `movies`, `books`, one by id, `names`) comes decrypted, through the `Reveal` trait: a media's name (`.bin` suffix of older clients dropped) and description, a person's, tag's or series' name and other names, a tag's path, a movie's or book's name (the fields the web app decrypts). A text that does not decrypt stays as stored. The apps never decrypt names. The copy's own reads (search, sort by name) still see the stored, encrypted names.
- **Filters** (`filter.rs`): `Sorting` and `MediaFilter` hold what the user set, in the user's units with inclusive ranges (megabytes, minutes, local days as `time::Date`, the 0–10 rating); only `MediaFilter::query` turns them into a `MediaQuery`, so an app never builds a grid's query itself. The server and the copy compare dates and durations strictly and sizes and ratings inclusively: the ±1 adjustments live in `query`, checked against the store by `a_filters_bounds_match_both_ends`. A local day's start comes from the app (`day_start`, its time zone and daylight saving; `utc_day_start` for UTC). A picked tag without a confidence gets `DEFAULT_TAG_CONFIDENCE` (the server and the copy would apply no minimum), so a control starting there shows what applies. `tokens` gives each set filter's wording, `remove` clears one.
- **Wording**: English, in `text.rs` and the views (`sync_detail`, `SessionView::message`). The apps show it as is.

## Commands

```bash
cargo test --all-features
cargo clippy --all-targets --all-features -- -D warnings
cargo check --no-default-features --features mirror        # the engine without SQLite
cargo check --no-default-features --features app           # the helpers alone
cargo fmt --check
cargo check --target wasm32-unknown-unknown --no-default-features --features js
cargo check --target wasm32-unknown-unknown --no-default-features --features http
cargo check --target wasm32-unknown-unknown --no-default-features --features js,mirror
cargo check --target wasm32-unknown-unknown --no-default-features --features http,mirror
# Without wasm-bindgen, as in Expo's Exact: the host gives the clock and random numbers.
RUSTFLAGS='--cfg getrandom_backend="custom"' cargo check --target wasm32-unknown-unknown --no-default-features
RUSTFLAGS='--cfg getrandom_backend="custom"' cargo check --target wasm32-unknown-unknown --no-default-features --features mirror
RUSTFLAGS='--cfg getrandom_backend="custom"' cargo check --target wasm32-unknown-unknown --no-default-features --features app
cargo tree -i wasm-bindgen --target wasm32-unknown-unknown --no-default-features [--features mirror|app]   # must find nothing
cargo test --all-features mirror                         # the mirror against a fake server
cargo test --all-features app                            # the app state, on the same fake server
cargo run --example sign_in --features open-browser   # needs REDSEAT_GOOGLE_DESKTOP_CLIENT_ID/_SECRET
```
