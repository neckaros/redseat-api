//! Rust client for Redseat media servers.
//!
//! The data types are the server's own, from `rs-plugin-common-interfaces`, and
//! encrypted libraries use the server's own implementation, from `redseat-crypto`.

/// Data exchanged with the server: libraries, medias, movies, series, events...
pub use rs_plugin_common_interfaces::domain as types;

/// Encryption of encrypted libraries, byte-compatible with the server.
pub use redseat_crypto as crypto;

#[cfg(test)]
mod tests {
    use super::types::library::{LibraryType, ServerLibrary};

    #[test]
    fn reads_a_library_as_the_server_sends_it() {
        let library: ServerLibrary = serde_json::from_value(serde_json::json!({
            "id": "lib1",
            "name": "Photos",
            "source": "PathProvider",
            "type": "photos",
            "settings": {}
        }))
        .unwrap();
        assert_eq!(library.kind, LibraryType::Photos);
    }
}
