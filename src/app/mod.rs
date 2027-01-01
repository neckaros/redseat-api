//! The state every Redseat app shows (feature `app`), so each app only draws it: a
//! desktop app on GPUI, an Exact app, native mobile apps through bindings.
//!
//! - [`ServerCopy`]: a server through its local copy ([`Mirror`](crate::Mirror)): the
//!   connection in the background, the libraries in the sidebar's order, a library as
//!   its grid shows it ([`LibraryView`]: its count, held still while it syncs, and the
//!   sync's progress), its medias in the grid's order, the names of its people and
//!   tags, where its files are, and the user's changes (offline too, through the
//!   copy's action queue: what waits, what failed, retry and discard).
//! - [`account`]: the user's account: restoring the saved session (offline too, with
//!   the user known from the last run), the Google sign-in, signing out, the user's
//!   servers, and the session token the server connections use.
//! - [`TokenStore`]: the cloud session token between runs, and the stores the apps
//!   share ([`MemoryTokenStore`], `FileTokenStore`, `KeyringTokenStore` with feature
//!   `keyring`).
//! - [`devices`]: the devices the user is signed in on: what each says in the list, and
//!   what this one tells of itself.
//! - [`details`]: a media's details panel: its info rows, dates, place, relations as
//!   chips, what its "Add" field offers, its faces, what the user may change, and the
//!   queue actions of its chips.
//! - [`filter`]: a grid's order and filters as the user sets them, their tokens'
//!   wording, and the query they make.
//! - [`timeline`]: the fast scroller of a grid sorted by a date: its months, and what a
//!   place of its track shows and says.
//! - [`rows`]: a grid of rows whose cells have the shape of their media, for an app that
//!   shows one rather than square cells.
//! - [`overview`]: a server's Overview in its settings: what the user is on it, how
//!   this device reaches it, the addresses it reports, and leaving or deleting it.
//! - [`library_settings`]: a library's page in a server's settings: its fields and
//!   the change they make, maintenance, media embeddings, password protection,
//!   stats, deleting it, and a new library.
//! - [`backups`]: a server's backups in its settings: their cards, live status and
//!   files, when they run, and the form that creates or changes one.
//! - [`plugins`]: a server's plugins in its settings: their cards, the changes their
//!   buttons make, their parameters, adding one from its repository, and a library's
//!   plugins to sign in again.
//! - [`blockers`]: what the server needs a person for (an anti-bot check, a sign-in)
//!   and the work waiting on it: the list kept current, its wording and badge, and
//!   what solving each takes (a site's session from a browser, or a credential).
//! - [`sites`]: a server's gallery-dl sites in its settings: the list and its search,
//!   adding one, and signing in to one in a browser (its cookies as a credential).
//! - [`tools`]: the programs a server downloads and runs (FFmpeg, yt-dlp, gallery-dl) in
//!   its settings: their versions and their update.
//! - [`browser`]: what an app's web browser opens: addresses, links, sign-in windows.
//! - [`page_capture`]: what a browser in the app finds in a page to add to a library: the
//!   files it loads, what the user's page parsers read of it, and the downloads to ask.
//! - [`text`]: what the screens say: durations, sizes, times ago, the sync's
//!   progress, cloud errors.
//! - [`tracks`]: a video's audio and subtitle tracks: their labels and the ones to
//!   play first.
//! - [`live`]: live TV: a library's channel groups, the channels of one with their
//!   qualities and logos, and the stream a channel plays first.
//! - [`player`]: what a video player needs of a movie or an episode: its files as a
//!   player reads them, where one streams from, and the episode that comes after.
//! - [`downloads`] (native): files kept offline to play without the server (in-process
//!   or handed to a mobile OS downloader), and copies saved where the user chose.
//! - [`readiness`]: what a source waits for before it reads (a service must fetch it,
//!   a person must act) and the user's choice then (Prepare, Open in Browser, Verify,
//!   Play Another Source, Cancel); with `mirror`, a media's readiness before it plays
//!   and its preparation's progress.
//! - [`sources`]: a movie's or an episode's files found online by the server's
//!   plugins: grouped, ranked, played or added to the library, or the best one that
//!   works played or added (Play Best, Add Best); and a person's media (what they
//!   posted), added tagged with them.
//! - [`lookup`]: new titles and people found online by the library's metadata sources,
//!   by source, and adding one with its tags, people and series.
//! - [`convert`]: video conversions: the editor's fields, their checks and the
//!   request they make, the grid's one-click qualities, saved presets, and (with
//!   `mirror`) the server's conversions as they go.
//! - [`uploads`]: the files the server adds to its libraries as they go: downloaded
//!   from a link or a source, or sent by a device.
//! - [`photo_backup`] (native): a phone's photos backed up to photo libraries: the
//!   passes, what is sent, linked or failed, and the photos whose media was deleted.
//! - [`person`]: a person's page: their names, life, bio and links, and the photos,
//!   titles or books of theirs the library holds; changing them.
//! - [`epub`] (feature `epub`, native): what an EPUB file says of its book: its title,
//!   authors, series, ids and cover.
//! - [`epub_import`] (with `mirror` too): that file imported as a new book: its form,
//!   what the metadata sources suggest for it, and the import, which goes on from what
//!   was done when it is tried again.
//! - [`edit`]: the edit forms of a movie, a show and a tag, and deleting a title.
//! - [`suggest`]: what an item found online would change in a form, field by field.
//! - [`photo_edit`] (feature `photo-edit`, native): editing a photo: crop, straighten,
//!   light, colours, looks, drawings, shapes, texts and images over it, blur and mosaic,
//!   undo, and the new photo added beside its original.
//! - [`photos`] (feature `photos`, native): a photo decoder (HEIC and AVIF with their
//!   features, orientation, Display P3 to sRGB, scaling, JPEG encoding) and, with
//!   `mirror`, the viewers' full-size photos kept on disk ([`photos::FullPhotos`]).
//!
//! The state is read, not pushed: an app reads what it shows, and reads it again when
//! a [`Change`] says it changed. That fits every UI: an Exact source observes a topic,
//! a GPUI view calls `cx.notify()`, a SwiftUI or Compose model publishes the value
//! read. Reads of the copy are async (SQLite); the rest answers at once.
//!
//! The module starts no runtime of its own: on native targets [`ServerCopy::open`] runs
//! on the tokio runtime it is called in, and [`ServerCopy::with_mirror`] takes the
//! app's [`Runtime`](crate::mirror::Runtime), as the mirror does.

pub mod account;
pub mod backups;
pub mod blockers;
#[cfg(feature = "mirror")]
pub mod books;
pub mod browser;
#[cfg(feature = "mirror")]
pub mod catalog;
pub mod convert;
pub mod details;
pub mod devices;
#[cfg(all(feature = "mirror", not(target_arch = "wasm32")))]
pub mod downloads;
#[cfg(feature = "mirror")]
pub mod edit;
#[cfg(all(feature = "epub", not(target_arch = "wasm32")))]
pub mod epub;
#[cfg(all(feature = "epub", feature = "mirror", not(target_arch = "wasm32")))]
pub mod epub_import;
pub mod filter;
#[cfg(not(target_arch = "wasm32"))]
pub mod hash;
pub mod library_settings;
#[cfg(feature = "mirror")]
pub mod live;
#[cfg(feature = "mirror")]
pub mod lookup;
pub mod overview;
pub mod page_capture;
#[cfg(feature = "mirror")]
pub mod people;
#[cfg(feature = "mirror")]
pub mod person;
#[cfg(feature = "mirror")]
pub mod person_follows;
#[cfg(feature = "mirror")]
pub mod person_queue;
#[cfg(all(feature = "mirror", not(target_arch = "wasm32")))]
pub mod photo_backup;
#[cfg(all(feature = "photo-edit", not(target_arch = "wasm32")))]
pub mod photo_edit;
#[cfg(all(feature = "photos", not(target_arch = "wasm32")))]
pub mod photos;
#[cfg(feature = "mirror")]
pub mod player;
pub mod plugins;
pub mod readiness;
#[cfg(feature = "mirror")]
mod reveal;
pub mod rows;
#[cfg(feature = "mirror")]
mod server;
pub mod sites;
#[cfg(feature = "mirror")]
pub mod sources;
#[cfg(feature = "mirror")]
pub mod suggest;
pub mod text;
pub mod timeline;
mod tokens;
pub mod tools;
pub mod tracks;
#[cfg(feature = "mirror")]
pub mod uploads;

#[cfg(feature = "mirror")]
pub use crate::mirror::{
    Action, ActionCounts, ActionStatus, ArtworkRequest, BookChange, ItemIds, ItemImage,
    MovieChange, PersonChange, QueuedAction, Related, RelatedEpisode, SerieChange, SyncKind,
    TagChange,
};
#[cfg(feature = "mirror")]
pub use server::{
    BIG_SYNC, BURST, Change, FIRST_WAIT, Ids, LibraryKind, LibraryStatus, LibrarySummary,
    LibrarySync, LibraryView, MAX_IDS, OnChange, Reach, ServerCopy, grid_query, media_file_url,
    sort_libraries, thumb_url,
};
#[cfg(not(target_arch = "wasm32"))]
pub use tokens::FileTokenStore;
#[cfg(all(feature = "keyring", not(target_arch = "wasm32")))]
pub use tokens::KeyringTokenStore;
pub use tokens::{MemoryTokenStore, TokenStore};
