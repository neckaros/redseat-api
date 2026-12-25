//! The hash of a file as the server keeps it (a media's `md5`, though SHA-256): what
//! tells the server a file it already has ([`crate::LibraryApi::media_exists`]).

use std::io::Read as _;
use std::path::Path;

use sha2::{Digest as _, Sha256};

/// The SHA-256 of the file at `path`, hex, lower case: the server's hash of a media's
/// file. Reads it whole, by pieces: call it on a blocking thread.
pub fn file_hash(path: &Path) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1024 * 1024];
    loop {
        let read = match file.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        hasher.update(&buffer[..read]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

/// [`file_hash`] of a file held in memory.
#[cfg(all(feature = "photo-edit", not(target_arch = "wasm32")))]
pub(crate) fn bytes_hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

#[cfg(test)]
mod tests {
    #[test]
    fn hashes_as_the_server_does() {
        let path = std::env::temp_dir().join(format!("redseat-hash-{}", std::process::id()));
        std::fs::write(&path, b"abc").unwrap();
        let hash = super::file_hash(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(
            hash,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
