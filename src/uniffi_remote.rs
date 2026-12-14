//! UniFFI for the shared crate's types that an app's UniFFI types hold
//! (`rs-plugin-common-interfaces` has no `uniffi` feature): each is declared again as
//! it is there, under `#[uniffi::remote]`, and must stay the same. An app's own crate
//! that passes one of them in its exported functions says so with
//! `uniffi::use_remote_type!(redseat_api::types::image::ImageSize)`.

use crate::types::external_images::ImageType;
use crate::types::image::ImageSize;

/// Which image of an item: a poster (a person's portrait), a background, a still...
#[uniffi::remote(Enum)]
pub enum ImageType {
    Poster,
    Background,
    Still,
    Card,
    ClearLogo,
    ClearArt,
    Custom(String),
}

/// The server's sizes of an image: its longest side fit in 258 (`Thumb`), 512 (`Small`)
/// or 1024 (`Large`) pixels, or a width.
#[uniffi::remote(Enum)]
pub enum ImageSize {
    Thumb,
    Small,
    Large,
    Custom(u32),
}
