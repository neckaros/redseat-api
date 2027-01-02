# REDSEAT-API

Rust client library for Redseat media servers. Rust counterpart of the TypeScript packages `@redseat/api`, `@redseat/api-http` and `@redseat/api-webrtc` (in `C:\Devs\redseat-svelte\packages`).

Used by `C:\Devs\redseat_gpui` (desktop app) and meant to be embedded in other apps.

This file holds what every change needs. How each part works, and why, is in `docs/`: read the doc of the part you are about to change, and update it in the same change when what it describes changes.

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
| `error` | `RedseatErrorKind` | One `Error` enum, `ErrorKind`, `Error::from_status` (a 409 whose body is a `MediaReadiness` is `Error::NotReady`, `Error::readiness`; a refused duplicate is `Error::Duplicate`, with the id of the item there) |
| `cloud` | mobile `core/src/services/auth.ts`, `api-http/src/control-plane.ts` | Cloud sign-in (better-auth), session, server list (with the owner's `uid`, `CloudServer::owned_by`), server token, leaving a server or forgetting a saved one (`remove_saved_server`), deleting an owned one (`delete_server`), the user's page parsers and pinned browser tabs (`pinned_tabs`, `pin_tab`, `unpin_tab`: `Account` has them with its session), the devices they are signed in on (`devices`, `register_device`, `rename_device`, `sign_out_device`: `app::devices`). Cloud types (`CloudServer`, `ServerToken`...) live here |
| `call` | none | `Call<T>`: one request and the reader of its answer, without I/O. See "Calls without I/O" below |
| `client` | `api/src/client.ts` | `RedseatClient`: auth header, token refresh before expiry and after a 401, typed `/sse` stream |
| `server`, `library` | `api/src/server.ts`, `api/src/library.ts` | `ServerApi`, `LibraryApi`: the calls the gallery apps use. See `docs/CALLS.md` |
| `encrypted` | none (the TS client downloads encrypted files whole) | `EncryptedMediaReader`: the plaintext of an encrypted media by ranges, decrypting only the blocks or chunks read, from the server or from a file kept offline (the bytes the server serves) |
| `library_keys`, `record`, `texts` | none | Encrypted libraries: the keys of an unlocked one, a media's encrypted record, the encrypted texts of every item. See `docs/ENCRYPTION.md` |
| `events` | `api/src/sse-types.ts` | `ServerEvent`, server event names |
| `sse` | `api-http/src/sse-fetch.ts` | SSE parsing, transport-neutral |
| `direct` | `api-http/src/direct.ts` | Server address candidates and probing |
| `http` (feature `http`) | `api-http/src/http-transport.ts`, `client.ts` | reqwest + rustls transport, `connect` picks the address. Asks for zstd or gzip answers and decompresses them (native; on wasm the browser does) |
| `google` (feature `desktop-auth`, native only) | none | Google sign-in in the browser: loopback redirect, PKCE |
| `mirror` (features `mirror`, `sqlite`) | the phone app's `packages/core/src/services/sync.ts`, `sse-sync.ts`, `db/migrations.ts` | Local copy of a server's libraries: background sync, live events, local reads, thumbnail disk cache, the action queue. `sqlite` adds `SqliteStore`, `Mirror::open` and `ServerCopy::open` (native). See `docs/MIRROR.md` |
| `app` (feature `app`) | `redseat-exact/data/src`, `redseat_gpui` and the phone and TV apps | The state every app shows: `ServerCopy`, the account, and a module per screen. See `docs/APP_STATE.md`, then the doc of the screen |

Library code never unwraps (`deny(clippy::unwrap_used...)`). The crate needs Rust 1.98 (`rust-version`) and builds on the toolchain the apps pin (`rust-toolchain.toml`).

## Docs

| Doc | What it covers |
|-----|----------------|
| `docs/FEATURES.md` | Cargo features, their targets and pinned versions, the types UniFFI marks and how to add one |
| `docs/CALLS.md` | The calls of `ServerApi` and `LibraryApi` by subject, media files and uploads, search streams |
| `docs/MIRROR.md` | The local copy: schema and migrations, sync, scheduling, connection, thumbnail cache, artwork, what the user watched, ratings, changes made on another device, the action queue, the photo backup's tables |
| `docs/ENCRYPTION.md` | Encrypted libraries: keys and keyring, the record of a media, texts, files by ranges, the calls that encrypt, the map and the changes of a library locked or not |
| `docs/APP_STATE.md` | `app` in general: its files and parts, what goes there, runtime, account, connection, library view, encrypted names |
| `docs/CATALOG.md` | Movies and shows: catalog, combined catalog, home queries, edit forms (a tag's too) and what an item found online would change in them |
| `docs/BOOKS.md` | Books, the album reader, lookup of new titles, reading and importing an EPUB |
| `docs/PEOPLE.md` | The people's list and its groups, a person's page, the people import queue |
| `docs/PLAYBACK.md` | Tracks, player, live TV, readiness before playing |
| `docs/SOURCES.md` | Files found by plugins: groups, ranking, play, add, preview |
| `docs/PAGE_CAPTURE.md` | What an app's browser finds in a page to add: its files, the page parsers, the requests made |
| `docs/PHOTOS.md` | The photo decoder and full-size cache, the photo editor, details panel, filters, the grid's fast scroller |
| `docs/TRANSFERS.md` | Downloads, video conversions, uploads, the photo backup |
| `docs/SERVER_SETTINGS.md` | A server's settings: overview, libraries, backups, plugins, sites, tools, and blockers |

## Rules that apply everywhere

- **`app` holds state and wording two apps share**, or that a new app would need, UI-free. Not drawing, not platform APIs: those stay in the apps, behind a trait here when the state needs them (`TokenStore`).
- **An app is told a `Change` and reads again**; it gets no pushed values or list diffs.
- **What crosses UniFFI** (the catalog, sources, readiness, live TV) is small values (ids, names, `ItemImage`), never a request or a whole item.
- **Wording** is English, in `app/text.rs` and the views; the apps show it as is.
- **The mirror's engine** (`mirror/mod.rs`, `mirror/sync.rs`) never starts a task, waits or touches a file itself: it goes through `MirrorStore`, `ThumbStore` and `Runtime`, which is what lets it build on wasm.
- **Schema**: a new server field needs no migration (items are kept as JSON); a new filtered or sorted column does.
- **Encrypted libraries** are stored as sent, names included, and their files stay encrypted on disk. `ServerCopy` decrypts what it hands the apps. Never trust what the server says in clear of one with a keyring, and never send it anything in clear: a new field of a media goes on a side in `record::split`.
- **`src/uniffi_remote.rs`** declares the shared crate's types that cross UniFFI again: check them when that crate changes.

## Calls without I/O

Every one-request call is written once, as a builder in a `calls` module (`server::calls`, `library::calls` with the library id first, `cloud::calls`) that returns a `Call<T>`: the `Request` and a pure reader of the `Response`. The async method is `self.client.run(calls::name(...)?)`. A host that sends requests itself (Exact on the web, where the WebAssembly module can only hand over a request and read the reply later; a UniFFI binding) sends `call.request` with `Request::bearer(token)` and reads the answer with `call.parse(response)`, which maps a non-2xx status like the transports do (`Error::from_status`).

- A new call: add its builder to the `calls` module, then the async method as a one-line wrapper. Do not build a request in the async method.
- Built requests to a server carry no token: `RedseatClient` adds it, refreshes it before expiry (`ServerToken::expires_within`) and retries once after a 401. `parse` takes `&self`, so a host can read the retried answer with the same call. Cloud calls carry the session token they are given.
- Several requests in a row: the reader of the first step gives the next `Call` (`cloud::calls::sign_in_with_google_id_token` is a `Call<Call<CloudSession>>`). Calls that need the transport's base URL (token URLs, share URLs), a key (`get_thumb`, `get_media`), several requests (`set_passphrase`), ranges or a stream stay async-only.
- `call.rs`, the builders and their readers must build on `wasm32-unknown-unknown` without features (with `--cfg getrandom_backend="custom"`, and no `wasm-bindgen`).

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
cargo tree -i wasm-bindgen --target wasm32-unknown-unknown --no-default-features [--features mirror|app|photos,heic,avif,mirror]   # must find nothing
cargo check --no-default-features --features photos         # the decoder alone (also photos,heic / photos,avif / photos,mirror / photo-edit)
cargo check --no-default-features --features epub           # the EPUB reader alone (also epub,mirror: the import)
cargo test --all-features mirror                         # the mirror against a fake server
cargo test --all-features app                            # the app state, on the same fake server
cargo run --example sign_in --features open-browser   # needs REDSEAT_GOOGLE_DESKTOP_CLIENT_ID/_SECRET
```
