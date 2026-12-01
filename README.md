# redseat-api

Rust client for [Redseat](https://github.com/neckaros/redseat_rust) media servers. Work in progress.

- Data types are the server's own, from [`rs-plugin-common-interfaces`](https://crates.io/crates/rs-plugin-common-interfaces) (`redseat_api::types`).
- Encrypted libraries use the server's own implementation, from [`redseat-crypto`](https://crates.io/crates/redseat-crypto) (`redseat_api::crypto`).
- Builds for `wasm32-unknown-unknown`. UniFFI and wasm-bindgen bindings are planned.

Licensed under MIT or Apache-2.0, at your option.
