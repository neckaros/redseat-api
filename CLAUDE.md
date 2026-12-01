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

## Commands

```bash
cargo test
cargo check --target wasm32-unknown-unknown
```
