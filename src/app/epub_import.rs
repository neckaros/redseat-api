//! Importing an EPUB of the device as a new book (features `epub` and `mirror`, native):
//! the phone app's `epub-import-modal.tsx`.
//!
//! [`EpubImport::open`] reads the file ([`super::epub`]), kept by the app while its screen
//! is open. [`EpubForm`] is what the user checks and corrects. Where
//! [`BookAccess::lookup`](super::books::BookAccess::lookup) allows it, the library's
//! metadata sources suggest books: [`Lookup::search_book`](super::lookup::Lookup::search_book)
//! with [`EpubForm::search`], then [`EpubForm::changes`] and [`EpubForm::apply`].
//! [`EpubImport::import`] then does it all, in this order:
//!
//! 1. the server is asked for the file's hash: when a book has the file, there is
//!    nothing to do ([`EpubOutcome::AlreadyThere`]);
//! 2. the file is sent, of no book, unless the library has it;
//! 3. each author, then the series, is found by its name (a suggested series by its ids
//!    first), in the copy, then on the server, else created;
//! 4. the book is created; when the server has it already (its ISBN or another id), the
//!    file joins that one ([`EpubOutcome::Joined`]);
//! 5. the file is linked to the book, its people and its series by the copy's action
//!    queue: from there it is never lost, even if the app is closed;
//! 6. the cover becomes the book's poster. Without it the book is imported all the same
//!    ([`EpubImported::cover_failed`]).
//!
//! **Trying again** goes on from what was done: nothing is sent or created twice, even
//! when an answer was lost. Once the app was closed too: the file is found by its hash,
//! and a book left without its file by its name and its EPUB's infos. Two calls at once
//! are one import: the second waits, and gets the first one's result.
//!
//! **Cancelling** ([`EpubImport::cancel`], or the call dropped) stops it before the book
//! is created: at most a file of no book is left, which the next import takes. Past
//! that it goes on to its end, so no book is left without its file.
//!
//! **An encrypted library** gets nothing in clear that names the book: its name, its
//! description, its authors' and its series' names go encrypted with the text key, as
//! an edit's do. Its ISBN and other ids, its original title and what `params` keeps are
//! left out: the server would read them. So is the poster, which the server stores as
//! it reads it; the cover is the file's thumbnail there, encrypted with it.

mod form;

#[cfg(all(test, feature = "sqlite"))]
mod tests;

pub use form::{BookField, BookFieldChange, EpubForm, FieldEffect, SourceMetadata};

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::sync::{Mutex as AsyncMutex, oneshot, watch};

use super::ServerCopy;
use super::details::RelationKind;
use super::epub::{EpubError, EpubInfos, read_epub};
use super::lookup::{LookupKind, in_copy, title_ids};
use super::uploads::add_access;
use super::uploads::send::{FileRead, FileSender, SentFile, new_id, relations_of};
use crate::crypto::Key;
use crate::error::{Error, Result};
use crate::library::{LibraryApi, MediaItem};
use crate::mirror::Action;
use crate::mirror::runtime::blocking;
use crate::types::ItemWithRelations;
use crate::types::book::{Book, BookQuery};
use crate::types::library::{LibraryType, ServerLibraryForRead};
use crate::types::media::{FileEpisode, MediaForUpdate, MediaItemReference};
use crate::types::person::{PeopleQuery, Person};
use crate::types::serie::{Serie, SerieQuery};

/// The type of an EPUB file.
pub const EPUB_MIME: &str = "application/epub+zip";

/// The listener is told of progress alone at most this often.
const PROGRESS_EVERY: Duration = Duration::from_millis(250);

/// Whether the user may import an EPUB in `library`: a books library they can add files
/// to.
pub fn can_import(library: &ServerLibraryForRead) -> bool {
    library.kind == LibraryType::Books && add_access(library).files
}

/// What an import is doing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum EpubPhase {
    /// Nothing: not started, stopped or failed.
    #[default]
    Idle,
    /// The file is read, and asked of the server.
    Checking,
    Sending,
    /// Its authors and its series are found, or created.
    Matching,
    /// The book is created and its file linked. From here it is no longer cancelled.
    Creating,
    /// The cover is sent, and the copy gets the book.
    Finishing,
    Done,
}

impl EpubPhase {
    /// What the app shows; empty when idle.
    pub fn text(self) -> &'static str {
        match self {
            EpubPhase::Idle => "",
            EpubPhase::Checking => "Checking the library…",
            EpubPhase::Sending => "Sending the file…",
            EpubPhase::Matching => "Finding its authors and series…",
            EpubPhase::Creating => "Creating the book…",
            EpubPhase::Finishing => "Finishing…",
            EpubPhase::Done => "Imported",
        }
    }
}

/// Where an import stands, to show.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct EpubImportView {
    pub phase: EpubPhase,
    /// Bytes sent, out of `total` once known.
    pub sent: u64,
    pub total: Option<u64>,
}

impl EpubImportView {
    /// How much of the file is sent, from 0 to 1, while it is.
    pub fn progress(&self) -> Option<f64> {
        (self
            .total
            .filter(|total| *total > 0 && self.phase == EpubPhase::Sending))
        .map(|total| (self.sent as f64 / total as f64).min(1.))
    }
}

/// How an import ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum EpubOutcome {
    /// The book is new.
    Created,
    /// The library had the book already: the file was added to it.
    Joined,
    /// The library had the file already, of this book: nothing changed.
    AlreadyThere,
}

/// What an import did.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct EpubImported {
    /// The book: its page opens.
    pub book: String,
    /// The EPUB in the library.
    pub media: String,
    pub outcome: EpubOutcome,
    /// The book is imported, but its cover could not be saved.
    pub cover_failed: bool,
}

impl EpubImported {
    /// What the user should know, when it did not all go as usual.
    pub fn notice(&self) -> Option<&'static str> {
        match self.outcome {
            EpubOutcome::AlreadyThere => Some("This EPUB is already in the library."),
            EpubOutcome::Joined => {
                Some("The library already had this book: the EPUB was added to it.")
            }
            EpubOutcome::Created if self.cover_failed => {
                Some("The EPUB was imported, but its cover could not be saved.")
            }
            EpubOutcome::Created => None,
        }
    }
}

/// The import of one EPUB. Cheap to clone: clones share it.
#[derive(Clone)]
pub struct EpubImport {
    shared: Arc<Shared>,
}

impl std::fmt::Debug for EpubImport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EpubImport").finish_non_exhaustive()
    }
}

struct Shared {
    copy: ServerCopy,
    library: String,
    path: PathBuf,
    /// The file's name in the library.
    name: String,
    infos: EpubInfos,
    runtime: tokio::runtime::Handle,
    listener: Arc<dyn Fn() + Send + Sync>,
    view: Mutex<EpubImportView>,
    /// When the listener was last told a progress.
    told: Mutex<Option<Instant>>,
    /// Raised by [`EpubImport::cancel`].
    cancels: watch::Sender<u64>,
    /// Held by the import under way.
    done: AsyncMutex<Done>,
}

/// What was done so far, for the next try to go on from.
#[derive(Default)]
struct Done {
    /// The media of the file, of no book yet.
    media: Option<String>,
    /// The authors and the series found or created: their ids, by [`folded`] name.
    people: HashMap<String, String>,
    series: HashMap<String, String>,
    /// A creation was asked and its answer did not come: it may have been made.
    unsure: bool,
    /// In an encrypted library, the book's name and how it was sent encrypted: sent the
    /// same again, a book it named is known by it.
    name: Option<(String, String)>,
    /// The book, and whether it is new.
    book: Option<(String, EpubOutcome)>,
    linked: bool,
    result: Option<EpubImported>,
}

/// The library while its server answers, and its text key when it is encrypted.
struct Library {
    api: LibraryApi,
    key: Option<Key>,
}

/// What the book is created with.
struct Parts {
    media: String,
    people: Vec<String>,
    serie: Option<String>,
}

/// A name as names are compared: without the spaces around it, whatever its case.
fn folded(name: &str) -> String {
    name.trim().to_lowercase()
}

fn references(ids: &[String]) -> Vec<MediaItemReference> {
    (ids.iter())
        .map(|id| MediaItemReference {
            id: id.clone(),
            conf: None,
            model: None,
        })
        .collect()
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn cancelled() -> Error {
    Error::Cancelled {
        message: "the import was cancelled".to_owned(),
    }
}

impl EpubImport {
    /// Reads the EPUB at `path`, to import it in `library`. `name` is the file's name when
    /// it is not the path's (a copy made for the import). `listener` is called on each
    /// change of [`Self::view`], on the runtime's threads. Call it on a tokio runtime: the
    /// import runs there.
    pub async fn open(
        copy: ServerCopy,
        library: &str,
        path: impl Into<PathBuf>,
        name: Option<String>,
        listener: impl Fn() + Send + Sync + 'static,
    ) -> std::result::Result<EpubImport, EpubError> {
        let runtime = tokio::runtime::Handle::current();
        let path = path.into();
        let file = SentFile {
            name,
            ..SentFile::new(&path)
        };
        let name = file.name();
        let read = {
            let (path, name) = (path.clone(), name.clone());
            blocking(Some(&runtime), move || read_epub(&path, Some(&name)))
        };
        let infos = (read.await).map_err(|error| EpubError::File {
            reason: error.to_string(),
        })??;
        Ok(EpubImport {
            shared: Arc::new(Shared {
                copy,
                library: library.to_owned(),
                path,
                name,
                infos,
                runtime,
                listener: Arc::new(listener),
                view: Mutex::default(),
                told: Mutex::default(),
                cancels: watch::Sender::new(0),
                done: AsyncMutex::default(),
            }),
        })
    }

    /// What the EPUB says of its book: its cover to show, and [`EpubForm::new`].
    pub fn infos(&self) -> &EpubInfos {
        &self.shared.infos
    }

    /// Where the import stands.
    pub fn view(&self) -> EpubImportView {
        *lock(&self.shared.view)
    }

    /// Imports the EPUB as `form` says. After an error, call it again: it goes on from
    /// what was done. Called while it runs, it waits for that import and gives its
    /// result; once done, it gives the same result again. Dropping the call cancels it,
    /// as [`Self::cancel`].
    pub async fn import(&self, form: &EpubForm) -> Result<EpubImported> {
        let (_waiting, given_up) = oneshot::channel::<()>();
        let mut cancels = self.shared.cancels.subscribe();
        let stop = async move {
            tokio::select! {
                _ = cancels.changed() => {}
                _ = given_up => {}
            }
        };
        let (shared, form) = (Arc::clone(&self.shared), form.clone());
        // On the import's runtime: awaited from any executor, and not stopped halfway
        // through the creation of the book when this is dropped.
        let task = (self.shared.runtime).spawn(async move { shared.import(&form, stop).await });
        task.await.unwrap_or_else(|error| {
            Err(Error::Cancelled {
                message: error.to_string(),
            })
        })
    }

    /// Stops the import under way before it creates the book; past that it goes on to
    /// its end ([`EpubPhase::Creating`]).
    pub fn cancel(&self) {
        self.shared.cancels.send_modify(|count| *count += 1);
    }
}

impl Shared {
    /// Tells the listener, never inside the app's own call.
    fn tell(&self) {
        let listener = Arc::clone(&self.listener);
        self.runtime.spawn(async move { listener() });
    }

    fn set_phase(&self, phase: EpubPhase) {
        *lock(&self.view) = EpubImportView {
            phase,
            ..Default::default()
        };
        self.tell();
    }

    /// Bytes of the file sent: told at most every [`PROGRESS_EVERY`].
    fn sent_bytes(&self, sent: u64, total: u64) {
        {
            let mut view = lock(&self.view);
            if view.phase != EpubPhase::Sending {
                return;
            }
            (view.sent, view.total) = (sent, Some(total));
        }
        let mut told = lock(&self.told);
        if told.is_none_or(|at| at.elapsed() >= PROGRESS_EVERY) || sent >= total {
            *told = Some(Instant::now());
            drop(told);
            self.tell();
        }
    }

    /// One try, after the one under way, until `stop` ends.
    async fn import(
        self: &Arc<Self>,
        form: &EpubForm,
        stop: impl Future<Output = ()>,
    ) -> Result<EpubImported> {
        let mut stop = std::pin::pin!(stop);
        let mut done = tokio::select! {
            biased;
            _ = &mut stop => return Err(cancelled()),
            done = self.done.lock() => done,
        };
        if let Some(result) = &done.result {
            return Ok(result.clone());
        }
        let result = async {
            if let Some(problem) = form.problem() {
                return Err(Error::transport(problem));
            }
            let library = self.library()?;
            let parts = tokio::select! {
                biased;
                _ = &mut stop => return Err(cancelled()),
                parts = self.parts(&library, form, &mut done) => parts?,
            };
            match parts {
                Ok(parts) => self.create(&library, form, parts, &mut done).await,
                Err(there) => {
                    // Its page reads it in the copy.
                    in_copy(&self.copy, &self.library, LookupKind::Book, &there.book).await;
                    Ok(there)
                }
            }
        }
        .await;
        if let Ok(result) = &result {
            done.result = Some(result.clone());
        }
        self.set_phase(match result {
            Ok(_) => EpubPhase::Done,
            Err(_) => EpubPhase::Idle,
        });
        result
    }

    /// The library, unlocked when it is encrypted: else nothing is sent.
    fn library(&self) -> Result<Library> {
        let mirror = self.copy.mirror();
        let api = (mirror.library_api(&self.library)).ok_or_else(|| Error::Network {
            message: "Connect to the server to import a book.".to_owned(),
            path: None,
        })?;
        let key = mirror.text_key(&self.library);
        if api.is_encrypted() && (key.is_none() || !api.has_passphrase()) {
            return Err(Error::PassphraseRequired);
        }
        let key = key.filter(|_| api.is_encrypted());
        Ok(Library { api, key })
    }

    /// Steps 1 to 3: the file in the library, then the people and the series of the
    /// book; or, as an error, the book that has the file already.
    async fn parts(
        self: &Arc<Self>,
        library: &Library,
        form: &EpubForm,
        done: &mut Done,
    ) -> Result<std::result::Result<Parts, EpubImported>> {
        let media = match &done.media {
            Some(media) => media.clone(),
            None => {
                let (media, book) = self.file(library, form).await?;
                if let Some(book) = book {
                    return Ok(Err(EpubImported {
                        book,
                        media,
                        outcome: EpubOutcome::AlreadyThere,
                        cover_failed: false,
                    }));
                }
                done.media.insert(media).clone()
            }
        };
        self.set_phase(EpubPhase::Matching);
        let mut people = Vec::new();
        for name in form.author_names() {
            people.push(self.person(library, &name, done).await?);
        }
        let serie = match form.series.trim() {
            "" => None,
            name => Some(self.serie(library, name, form, done).await?),
        };
        Ok(Ok(Parts {
            media,
            people,
            serie,
        }))
    }

    /// The media of the file, sent when the library lacks it, and the book it is of.
    async fn file(
        self: &Arc<Self>,
        library: &Library,
        form: &EpubForm,
    ) -> Result<(String, Option<String>)> {
        self.set_phase(EpubPhase::Checking);
        let runtime = Some(self.runtime.clone());
        let sender = FileSender::new(&self.copy, &self.library, None, runtime)?;
        let file = SentFile {
            name: Some(self.name.clone()),
            mimetype: Some(EPUB_MIME.to_owned()),
            thumbnail: (self.infos.cover.as_ref())
                .filter(|_| library.key.is_some())
                .map(|cover| cover.data.clone()),
            ..SentFile::new(&self.path)
        };
        let lang = Some(form.book.lang.trim().to_owned()).filter(|lang| !lang.is_empty());
        let infos = MediaForUpdate {
            lang,
            ..Default::default()
        };
        let (info, body) = match sender.read(&file, &new_id(), infos).await? {
            FileRead::There(media) => {
                let id = media.item.id.clone();
                let book = self.book_of(library, &id, Some(*media)).await?;
                return Ok((id, book));
            }
            FileRead::New(info, body) => (info, body),
        };
        self.set_phase(EpubPhase::Sending);
        let weak = Arc::downgrade(self);
        let sent = sender.api.upload_media(&info, body, move |sent, total| {
            if let Some(shared) = weak.upgrade() {
                shared.sent_bytes(sent, total);
            }
        });
        match sent.await {
            Ok(media) => Ok((media.id, None)),
            // Added by another device since its hash was asked.
            Err(Error::Duplicate { id, .. }) => {
                let book = self.book_of(library, &id, None).await?;
                Ok((id, book))
            }
            Err(error) => Err(error),
        }
    }

    /// The book a media is of: on the server, or by a change still to send (the link of
    /// an import made before the app was closed).
    async fn book_of(
        &self,
        library: &Library,
        media: &str,
        known: Option<MediaItem>,
    ) -> Result<Option<String>> {
        let relations = relations_of(&library.api, media, known).await?;
        if let Some(book) = (relations.books.into_iter().flatten()).next() {
            return Ok(Some(book));
        }
        let waiting = self.copy.actions(Some(&self.library)).into_iter();
        Ok(waiting
            .filter_map(|queued| match queued.action {
                Action::MediaBook { media: of, book } if of == media => Some(book),
                _ => None,
            })
            .next_back())
    }

    /// The names an encrypted library's server is asked for are encrypted, each time
    /// another way: it cannot find one. Its list is read whole instead, and only when it
    /// may have one the copy lacks: after a creation whose answer was lost.
    fn asks_server(library: &Library, done: &Done) -> bool {
        library.key.is_none() || done.unsure
    }

    /// The id of the person named `name`, created when there is none.
    async fn person(&self, library: &Library, name: &str, done: &mut Done) -> Result<String> {
        let key = folded(name);
        if let Some(id) = done.people.get(&key) {
            return Ok(id.clone());
        }
        let named = |people: Vec<Person>| {
            (people.into_iter())
                .find(|person| folded(&person.name) == key)
                .map(|person| person.id)
        };
        let mut found = named(self.copy.people(&self.library).await?);
        if found.is_none() && Self::asks_server(library, done) {
            let query = PeopleQuery {
                name: library.key.is_none().then(|| name.to_owned()),
                ..Default::default()
            };
            let people = library.api.get_people(&query).await?;
            found = named(self.copy.reveal(&self.library, people));
        }
        let id = match found {
            Some(id) => id,
            None => {
                done.unsure = true;
                let kind = RelationKind::Person;
                let created = self.copy.create_relation(&self.library, kind, name);
                created.await?
            }
        };
        done.unsure = false;
        done.people.insert(key, id.clone());
        Ok(id)
    }

    /// The id of the series named `name`, created when there is none: the one suggested
    /// is found by its ids first, and created with them.
    async fn serie(
        &self,
        library: &Library,
        name: &str,
        form: &EpubForm,
        done: &mut Done,
    ) -> Result<String> {
        let key = folded(name);
        if let Some(id) = done.series.get(&key) {
            return Ok(id.clone());
        }
        let suggested = form.known_series().filter(|_| library.key.is_none());
        let ids = (suggested.cloned()).map_or_else(Default::default, |s| title_ids(s.into()));
        let known = |series: Vec<ItemWithRelations<Serie>>| {
            (series.iter())
                .find(|serie| !title_ids(serie.item.clone().into()).is_disjoint(&ids))
                .or_else(|| (series.iter()).find(|serie| folded(&serie.item.name) == key))
                .map(|serie| serie.item.id.clone())
        };
        let mut found = known(self.copy.series(&self.library).await?);
        if found.is_none() && Self::asks_server(library, done) {
            let query = SerieQuery {
                name: library.key.is_none().then(|| name.to_owned()),
                ..Default::default()
            };
            let series = library.api.get_series(&query).await?;
            found = known(self.copy.reveal(&self.library, series));
        }
        let id = match (found, suggested) {
            (Some(id), _) => id,
            (None, Some(suggested)) => {
                done.unsure = true;
                let serie = ItemWithRelations {
                    item: Serie {
                        name: name.to_owned(),
                        ..suggested.clone()
                    },
                    relations: None,
                };
                match library.api.create_serie(&serie).await {
                    Ok(serie) => serie.item.id,
                    // It has it, under another name.
                    Err(Error::Duplicate { id, .. }) => id,
                    Err(error) => return Err(error),
                }
            }
            (None, None) => {
                done.unsure = true;
                let kind = RelationKind::Serie;
                let created = self.copy.create_relation(&self.library, kind, name);
                created.await?
            }
        };
        done.unsure = false;
        done.series.insert(key, id.clone());
        Ok(id)
    }

    /// Steps 4 to 6: the book, its file's link and its cover.
    async fn create(
        &self,
        library: &Library,
        form: &EpubForm,
        parts: Parts,
        done: &mut Done,
    ) -> Result<EpubImported> {
        self.set_phase(EpubPhase::Creating);
        let (book, outcome) = match &done.book {
            Some(book) => book.clone(),
            None => {
                let book = self.book(library, form, &parts, done).await?;
                done.book.insert(book).clone()
            }
        };
        if !done.linked {
            let actions = links(&parts, &book, form);
            self.copy.queue(&self.library, actions).await?;
            done.linked = true;
        }
        self.set_phase(EpubPhase::Finishing);
        let mut cover_failed = false;
        // The poster of a book the library had stays.
        if let Some(cover) = &self.infos.cover
            && library.key.is_none()
            && outcome == EpubOutcome::Created
        {
            let saved = library.api.update_book_poster(&book, &cover.data).await;
            cover_failed = saved.is_err();
        }
        // Its page reads it in the copy.
        in_copy(&self.copy, &self.library, LookupKind::Book, &book).await;
        Ok(EpubImported {
            book,
            media: parts.media,
            outcome,
            cover_failed,
        })
    }

    /// The id of the book: created, or one the library has.
    async fn book(
        &self,
        library: &Library,
        form: &EpubForm,
        parts: &Parts,
        done: &mut Done,
    ) -> Result<(String, EpubOutcome)> {
        let mut book = form.book(&parts.people, parts.serie.as_deref(), self.params(form));
        if let Some(key) = &library.key {
            book.item = encrypted(book.item, key, done)?;
        }
        if let Some(left) = self.left(library, form, &book.item, done).await? {
            return Ok(left);
        }
        done.unsure = true;
        let created = library.api.create_book(&book, false, false, false).await;
        let book = match created {
            Ok(book) => (book.item.id, EpubOutcome::Created),
            Err(Error::Duplicate { id, .. }) => (id, EpubOutcome::Joined),
            Err(error) => return Err(error),
        };
        done.unsure = false;
        Ok(book)
    }

    /// What the EPUB says that a book has no field for, kept in its `params`, where
    /// [`super::books`] reads the publisher.
    fn params(&self, form: &EpubForm) -> Value {
        let mut epub = json!({ "sourceFilename": self.name });
        let publisher = form.publisher.trim();
        if !publisher.is_empty() {
            epub["publisher"] = json!(publisher);
        }
        if let Some(published) = &self.infos.published {
            epub["published"] = json!(published);
        }
        if !self.infos.identifiers.is_empty() {
            epub["identifiers"] = json!(self.infos.identifiers);
        }
        epub
    }

    /// The book an import of this EPUB made and could not link, when it was stopped or
    /// its answer lost. By its name, its place in its series and its EPUB's infos on the
    /// server; in an encrypted library, a book of that name and place in the copy with no
    /// file, none waiting to be linked either, or the one this import sent.
    async fn left(
        &self,
        library: &Library,
        form: &EpubForm,
        sent: &Book,
        done: &Done,
    ) -> Result<Option<(String, EpubOutcome)>> {
        let files = self.copy.mirror().store().file_links(&self.library).await?;
        let has_file = |id: &str| files.books.get(id).is_some_and(|files| !files.is_empty());
        let name = folded(&form.book.name);
        // Books of two series may have one name: "Volume 1".
        let same_place =
            |book: &Book| book.serie_ref == sent.serie_ref && book.volume == sent.volume;
        // What the file says: the publisher may be typed otherwise since.
        let epub = |book: &Book| {
            let mut epub = (book.params.as_ref()?.get("epub")?.as_object()?).clone();
            epub.remove("publisher");
            Some(epub)
        };
        if library.key.is_none() {
            let query = BookQuery {
                name: Some(sent.name.clone()),
                ..Default::default()
            };
            let books = library.api.get_books(&query).await?;
            let same = (books.into_iter()).find(|book| {
                folded(&book.item.name) == name
                    && same_place(&book.item)
                    && epub(&book.item) == epub(sent)
            });
            return Ok(same.map(|book| {
                let outcome = match has_file(&book.item.id) {
                    true => EpubOutcome::Joined,
                    false => EpubOutcome::Created,
                };
                (book.item.id, outcome)
            }));
        }
        // The copy may lack the file of a book just imported.
        let waiting = self.copy.actions(Some(&self.library));
        let linked = |id: &str| {
            (waiting.iter())
                .any(|q| matches!(&q.action, Action::MediaBook { book, .. } if book == id))
        };
        let mut left = (self.copy.books(&self.library).await?.into_iter())
            .map(|book| book.item)
            .find(|book| {
                folded(&book.name) == name
                    && book.kind == sent.kind
                    && same_place(book)
                    && !has_file(&book.id)
                    && !linked(&book.id)
            });
        if left.is_none() && done.unsure {
            let books = library.api.get_books(&BookQuery::default()).await?;
            left = (books.into_iter().map(|book| book.item)).find(|book| book.name == sent.name);
        }
        Ok(left.map(|book| (book.id, EpubOutcome::Created)))
    }
}

/// What an encrypted library gets of a book: its texts encrypted, and nothing in clear
/// that names it. The name is encrypted once: sent again, it is the same.
fn encrypted(book: Book, key: &Key, done: &mut Done) -> Result<Book> {
    let encrypt = |text: &str| redseat_crypto::encrypt_text(key, text);
    let name = match &done.name {
        Some((clear, sent)) if *clear == book.name => sent.clone(),
        _ => {
            let sent = encrypt(&book.name)?;
            done.name = Some((book.name, sent.clone()));
            sent
        }
    };
    Ok(Book {
        name,
        kind: book.kind,
        serie_ref: book.serie_ref,
        volume: book.volume,
        chapter: book.chapter,
        year: book.year,
        airdate: book.airdate,
        overview: (book.overview.filter(|text| !text.is_empty()))
            .map(|text| encrypt(&text))
            .transpose()?,
        pages: book.pages,
        lang: book.lang,
        ..Default::default()
    })
}

/// What makes the file the book's, with its people and its place in the series. A link
/// to a series holds a whole place only: the book keeps 2.5.
fn links(parts: &Parts, book: &str, form: &EpubForm) -> Vec<Action> {
    let media = &parts.media;
    let mut actions = vec![Action::MediaBook {
        media: media.clone(),
        book: book.to_owned(),
    }];
    if !parts.people.is_empty() {
        actions.push(Action::MediaAddPeople {
            media: media.clone(),
            people: references(&parts.people),
        });
    }
    if let Some(serie) = &parts.serie {
        let volume = form.book.change(&Book::default()).volume;
        actions.push(Action::MediaAddSeries {
            media: media.clone(),
            series: vec![FileEpisode {
                id: serie.clone(),
                season: volume
                    .filter(|volume| {
                        volume.fract() == 0. && (0. ..=f64::from(u32::MAX)).contains(volume)
                    })
                    .map(|volume| volume as u32),
                episode: None,
                episode_to: None,
            }],
        });
    }
    actions
}
