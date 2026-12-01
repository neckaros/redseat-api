# REDSEAT-API

Rust client library for Redseat media servers. Rust counterpart of the TypeScript packages `@redseat/api`, `@redseat/api-http` and `@redseat/api-webrtc` (in `C:\Devs\redseat-svelte\packages`, read them with `git show HEAD:packages/...` if the working copy is empty).

Used by `C:\Devs\redseat_gpui` (desktop app) and meant to be embedded in other apps.

## Design decisions

- **One crate, cargo features per transport.** A core client (`RedseatClient`, `ServerApi`, `LibraryApi`, like the TS) talks through a `Transport` trait. HTTP + SSE is the first transport, behind a feature; WebRTC can come later the same way.
- **No hand-written API types.** Data types come from `rs-plugin-common-interfaces` (`crate::types`), the crate the server itself uses. A type the client needs that is still private to the server (`redseat_rust/src/domain` or `src/model`) is moved to that shared crate, not copied here.
- **Crypto is shared too.** Encrypted libraries use `redseat-crypto` (`crate::crypto`), the implementation the server uses. Never reimplement encryption here.
- **No UI or runtime ties.** No GPUI dependency. Async API; the app owns the runtime (the GPUI app runs tokio on a background thread).
- **Future bindings.** UniFFI (Swift, Kotlin, Python, React Native) and wasm-bindgen (web) wrappers are a future target. Keep the public API to plain data and async functions, and keep `cargo check --target wasm32-unknown-unknown` passing.

## Dependencies

`rs-plugin-common-interfaces` and `redseat-crypto` come from crates.io. Their sources are in `C:\Devs\redseat-interfaces`. To change one, publish a new version there, or use a temporary `[patch.crates-io]` path override while developing and remove it before merging.

## Structure

| Module | Port of | What |
|--------|---------|------|
| `transport` | `api/src/transport.ts` | `Transport` trait, `Request`/`Response`, raw events |
| `error` | `RedseatErrorKind` | One `Error` enum, `ErrorKind`, `Error::from_status` |
| `cloud` | mobile `core/src/services/auth.ts`, `api-http/src/control-plane.ts` | Cloud sign-in (better-auth), session, server list, server token. Cloud types (`CloudServer`, `ServerToken`...) live here |
| `client` | `api/src/client.ts` | `RedseatClient`: auth header, token refresh before expiry and after a 401, typed `/sse` stream |
| `server`, `library` | `api/src/server.ts`, `api/src/library.ts` | `ServerApi`, `LibraryApi`: libraries, medias pages, thumbnails, passphrase, whole media files (`get_media`), stream URLs for players (`media_url`), tags, people |
| `encrypted` | none (the TS client downloads encrypted files whole) | `EncryptedMediaReader`: the plaintext of an encrypted media by ranges, decrypting only the CBC blocks read |
| `events` | `api/src/sse-types.ts` | `ServerEvent`, server event names |
| `sse` | `api-http/src/sse-fetch.ts` | SSE parsing, transport-neutral |
| `direct` | `api-http/src/direct.ts` | Server address candidates and probing |
| `http` (feature `http`) | `api-http/src/http-transport.ts`, `client.ts` | reqwest + rustls transport, `connect` picks the address |
| `google` (feature `desktop-auth`, native only) | none | Google sign-in in the browser: loopback redirect, PKCE |

Media files: `media_url` gives a URL and the server token (`AuthorizedUrl`) for players that stream with HTTP range requests; it needs a transport with `Transport::http_base_url`. In an encrypted (`crypt`) library the server sends the file after its header and thumb: fetch it whole with `get_media`, which decrypts it, or read it by ranges with `open_encrypted_media` (servers with range support for encrypted files, redseat_rust #75).

Features: `http` and `desktop-auth` are default; `open-browser` adds `google::open_browser`. Library code never unwraps (`deny(clippy::unwrap_used...)`).

## Commands

```bash
cargo test
cargo clippy --all-targets --all-features
cargo fmt --check
cargo check --target wasm32-unknown-unknown --no-default-features
cargo check --target wasm32-unknown-unknown --no-default-features --features http
cargo run --example sign_in --features open-browser   # needs REDSEAT_GOOGLE_DESKTOP_CLIENT_ID/_SECRET
```
