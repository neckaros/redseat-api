//! UniFFI for the shared crate's types that an app's UniFFI types hold
//! (`rs-plugin-common-interfaces` has no `uniffi` feature): each is declared again as
//! it is there, under `#[uniffi::remote]`, and must stay the same. An app's own crate
//! that passes one of them in its exported functions says so with
//! `uniffi::use_remote_type!(redseat_api::types::image::ImageSize)`.

#[cfg(not(target_arch = "wasm32"))]
use std::path::PathBuf;

use crate::types::external_images::ImageType;
use crate::types::image::ImageSize;
use rs_plugin_common_interfaces::{RsFileType, RsLink, RsLinkType};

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

/// What a file found online is: a photo, a video, an album of several (a post)...
#[uniffi::remote(Enum)]
pub enum RsFileType {
    Directory,
    Photo,
    Video,
    Archive,
    Album,
    Book,
    Other,
}

/// Where something is from: an item of a platform (a site's post, a device's photo).
#[uniffi::remote(Record)]
pub struct RsLink {
    pub platform: String,
    pub kind: Option<RsLinkType>,
    pub id: String,
    pub file: Option<String>,
    pub user: Option<String>,
    pub user_name: Option<String>,
    pub plugin: Option<String>,
}

/// What an [`RsLink`] is.
#[uniffi::remote(Enum)]
pub enum RsLinkType {
    Post,
    Profile,
    Video,
    Photo,
    File,
    Other,
}

// A path of this device, as a string.
#[cfg(not(target_arch = "wasm32"))]
uniffi::custom_type!(PathBuf, String, {
    remote,
    try_lift: |path| Ok(PathBuf::from(path)),
    lower: |path| path.to_string_lossy().into_owned(),
});
