//! Titles found online by a library's metadata sources (the server's lookup plugins),
//! to add one to the library: "Add book", and a person's page.
//!
//! [`Lookup`] searches what the user types ([`Lookup::search`]), or a person's titles
//! ([`Lookup::search_person`]: a person's page), or a book by what is known of it
//! ([`Lookup::search_book`]: suggestions for an EPUB imported), and holds what it
//! found, grouped by source in the order they answer, the exact matches of each source first
//! (`match_type`), and more results of a source on demand ([`Lookup::more`]). Each
//! result has its title, its authors (a book), a meta line and a poster
//! ([`Lookup::poster`]); one the library has already is marked with its id
//! ([`LookupResult::existing`]). [`Lookup::add`] creates the title (a book with its
//! tags, people and series, made when the library lacks them) and gives its id once
//! the local copy has it.
//!
//! Books, movies or shows ([`LookupKind`]); a found title's page
//! ([`Lookup::found_page`]) is a book's only. The app reads [`Lookup::view`] and reads
//! it again when the listener is called.

#[cfg(test)]
pub(crate) mod tests;

use std::collections::HashSet;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures_util::StreamExt as _;
use tokio::sync::Notify;

use super::ServerCopy;
use super::books::{BookPage, book_page, book_type_label};
use super::catalog::status_label;
use super::sources::source_label;
use super::text;
use crate::error::{Error, Result};
use crate::library::LibraryApi;
use crate::mirror::FileLinks;
use crate::mirror::runtime::{Task, spawn};
use crate::types::ItemWithRelations;
use crate::types::book::Book;
use crate::types::library::{LibraryType, ServerLibraryForRead};
use crate::types::media::MediaItemReference;
use crate::types::movie::Movie;
use crate::types::person::Person;
use crate::types::rs_ids::RsIds;
use crate::types::serie::Serie;
use rs_plugin_common_interfaces::lookup::{
    RsLookupBook, RsLookupMatchType, RsLookupMetadataResult, RsLookupMetadataResultWrapper,
    RsLookupMovie, RsLookupPersonFilter, RsLookupSerie, SearchResultGroup,
};
use rs_plugin_common_interfaces::request::RsRequest;

/// What a [`Lookup`] searches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LookupKind {
    Book,
    Movie,
    Show,
}

/// What a library's user may search online and add: its kind of titles, with the
/// write role, not in an encrypted library ([`super::books::BookAccess::lookup`]'s
/// rule). `None` for a library of photos, or without that access.
pub fn lookup_kind(library: &ServerLibraryForRead) -> Option<LookupKind> {
    if !super::books::book_access(library).lookup {
        return None;
    }
    match library.kind {
        LibraryType::Books => Some(LookupKind::Book),
        LibraryType::Movies => Some(LookupKind::Movie),
        LibraryType::Shows => Some(LookupKind::Show),
        _ => None,
    }
}

/// Where adding a result stands.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum LookupAdd {
    #[default]
    Idle,
    Adding,
    /// In the library: its id.
    Added(String),
    Failed(String),
}

/// One title found.
#[derive(Debug, Clone, PartialEq)]
pub struct LookupResult {
    /// Unique in the view.
    pub key: String,
    pub title: String,
    /// A book's authors: "Brandon Sanderson, Jim Butcher".
    pub subtitle: String,
    /// "2012 · Manga · 480 pages", "2019 · 2h 5m", "2008 · Ended".
    pub meta: String,
    pub overview: Option<String>,
    /// The source found it by its id or its exact name.
    pub exact: bool,
    /// Its poster, read with [`Lookup::poster`].
    pub poster: Option<RsRequest>,
    /// The library has it already: its id.
    pub existing: Option<String>,
    pub add: LookupAdd,
    item: Found,
}

impl LookupResult {
    /// The book found, as its source gave it; `None` for a movie or a show.
    pub fn book(&self) -> Option<&ItemWithRelations<Book>> {
        match &self.item {
            Found::Book(book) => Some(book),
            _ => None,
        }
    }
}

/// What is known of a book, to find it online ([`Lookup::search_book`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct BookSearch {
    pub title: String,
    pub author: String,
    pub isbn13: String,
}

impl BookSearch {
    /// Its values, those filled in: `None` when blank.
    fn value(value: &str) -> Option<String> {
        Some(value.trim().to_owned()).filter(|value| !value.is_empty())
    }

    /// What is shown as searched: "The Book · 9781402894626 · Ada Author".
    pub fn query(&self) -> String {
        let values = [&self.title, &self.isbn13, &self.author];
        let values: Vec<String> = (values.into_iter())
            .filter_map(|value| Self::value(value))
            .collect();
        values.join(" · ")
    }
}

/// The most suggestions shown for a book ([`LookupView::suggestions`]).
pub const SUGGESTIONS: usize = 6;

/// A book found that may be the one searched.
#[derive(Debug, Clone, PartialEq)]
pub struct BookSuggestion {
    pub result: LookupResult,
    /// The name of the source that found it: "Open Library".
    pub source: String,
}

/// The title a result found, as its source gave it.
#[derive(Debug, Clone, PartialEq)]
enum Found {
    Book(ItemWithRelations<Book>),
    Movie(Movie),
    Show(Serie),
}

impl Found {
    /// Its ids in its sources.
    fn ids(&self) -> HashSet<String> {
        match self {
            Found::Book(book) => external_ids(&book.item),
            Found::Movie(movie) => title_ids(movie.clone().into()),
            Found::Show(serie) => title_ids(serie.clone().into()),
        }
    }
}

/// What one source found.
#[derive(Debug, Clone, PartialEq)]
pub struct LookupGroup {
    pub source_id: String,
    /// "Open Library".
    pub name: String,
    pub results: Vec<LookupResult>,
    /// It has more results: [`Lookup::more`].
    pub has_more: bool,
    pub loading_more: bool,
    next_page_key: Option<String>,
}

/// What a search shows.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct LookupView {
    /// What was searched (a person's search: their name); empty before a search.
    pub query: String,
    pub searching: bool,
    /// The search failed.
    pub error: Option<String>,
    /// The sources that answered with results, in the order they did.
    pub groups: Vec<LookupGroup>,
    /// "Searching…", "12 results from 2 sources", "No books found."
    pub summary: String,
}

impl LookupView {
    pub fn result(&self, key: &str) -> Option<&LookupResult> {
        (self.groups.iter())
            .flat_map(|group| group.results.iter())
            .find(|result| result.key == key)
    }

    /// The [`SUGGESTIONS`] books found shown first: the exact ones, then the others, in
    /// the sources' order.
    pub fn suggestions(&self) -> Vec<BookSuggestion> {
        let found = |exact: bool| {
            (self.groups.iter()).flat_map(move |group| {
                (group.results.iter())
                    .filter(move |result| result.exact == exact && result.book().is_some())
                    .map(|result| BookSuggestion {
                        result: result.clone(),
                        source: group.name.clone(),
                    })
            })
        };
        found(true).chain(found(false)).take(SUGGESTIONS).collect()
    }

    /// The results naming one of `ids`: the library's title `title`.
    fn mark_existing(&mut self, title: &str, ids: &HashSet<String>) {
        let results = (self.groups.iter_mut()).flat_map(|group| group.results.iter_mut());
        for result in results {
            if result.existing.is_none() && !result.item.ids().is_disjoint(ids) {
                result.existing = Some(title.to_owned());
            }
        }
    }

    fn result_mut(&mut self, key: &str) -> Option<&mut LookupResult> {
        (self.groups.iter_mut())
            .flat_map(|group| group.results.iter_mut())
            .find(|result| result.key == key)
    }
}

/// A search of new titles with adding one. Dropping it stops the search.
pub struct Lookup {
    shared: Arc<Shared>,
}

struct Shared {
    copy: ServerCopy,
    library: String,
    kind: LookupKind,
    listener: Arc<dyn Fn() + Send + Sync>,
    state: Mutex<State>,
    /// Told when an add ends: an add of the same title waits for it.
    added: Notify,
}

#[derive(Default)]
struct State {
    view: LookupView,
    tasks: Vec<Task>,
    /// Bumped by each new search: an older one's results do not land.
    generation: u64,
    /// What the sources are asked.
    asked: Asked,
    /// The external ids of the library's titles, by id, read at each search.
    owned: Vec<(String, HashSet<String>)>,
    /// The external ids of the titles being added.
    adding: Vec<HashSet<String>>,
}

/// What a search asks the sources.
#[derive(Debug, Clone, Default)]
enum Asked {
    /// Nothing.
    #[default]
    Nothing,
    /// The titles of this name.
    Name(String),
    /// The titles of this person.
    Person(Box<RsLookupPersonFilter>),
    /// This book.
    Book(BookSearch),
}

impl Shared {
    /// Tells the listener on the copy's runtime, never inside the app's own call.
    fn tell(&self) {
        let listener = Arc::clone(&self.listener);
        spawn(
            self.copy.runtime().as_ref(),
            Box::pin(async move { listener() }),
        );
    }

    fn api(&self) -> Result<LibraryApi> {
        (self.copy.mirror())
            .library_api(&self.library)
            .ok_or_else(not_connected)
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        let state = self.state.get_mut().unwrap_or_else(PoisonError::into_inner);
        for task in &state.tasks {
            task.abort();
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn not_connected() -> Error {
    Error::Network {
        message: "Connect to the server to search for new titles.".to_owned(),
        path: None,
    }
}

/// Why an encrypted library searches and adds no title found online.
fn not_encrypted() -> Error {
    Error::transport("Titles found online can't be added to an encrypted library yet.")
}

impl Lookup {
    /// A search of new titles of `kind` for `library`, nothing searched yet.
    /// `listener` is called on each change, on the copy's runtime.
    pub fn new(
        copy: ServerCopy,
        library: &str,
        kind: LookupKind,
        listener: impl Fn() + Send + Sync + 'static,
    ) -> Lookup {
        Lookup {
            shared: Arc::new(Shared {
                copy,
                library: library.to_owned(),
                kind,
                listener: Arc::new(listener),
                state: Mutex::default(),
                added: Notify::new(),
            }),
        }
    }

    /// What the search found so far.
    pub fn view(&self) -> LookupView {
        lock(&self.shared.state).view.clone()
    }

    /// Searches `typed` (spaces around left out) from scratch, stopping the search
    /// under way. Nothing typed: back to nothing searched.
    pub fn search(&self, typed: &str) {
        let typed = typed.trim().to_owned();
        self.start(typed.clone(), Asked::Name(typed));
    }

    /// Searches the titles of `person` from scratch, stopping the search under way:
    /// the sources search by a person filter (their name and ids, any role) instead
    /// of a name. [`LookupView::query`] is their name.
    pub fn search_person(&self, person: &Person) {
        // Their ids in the sources: the library's own means nothing to them.
        let mut ids: RsIds = person.clone().into();
        ids.remove("redseat");
        let filter = RsLookupPersonFilter {
            name: Some(person.name.clone()),
            ids: (!ids.is_empty()).then_some(ids),
            role: None,
        };
        let asked = Asked::Person(Box::new(filter));
        self.start(person.name.trim().to_owned(), asked);
    }

    /// Searches a book by its title, author and ISBN from scratch, those filled in,
    /// stopping the search under way: [`LookupView::suggestions`] are the books it may
    /// be. For books only ([`LookupKind::Book`]).
    pub fn search_book(&self, book: &BookSearch) {
        self.start(book.query(), Asked::Book(book.clone()));
    }

    fn start(&self, query: String, asked: Asked) {
        let generation = {
            let mut state = lock(&self.shared.state);
            state.asked = asked;
            for task in state.tasks.drain(..) {
                task.abort();
            }
            state.generation += 1;
            state.view = LookupView {
                searching: !query.is_empty(),
                query: query.clone(),
                ..Default::default()
            };
            state.view.summary = summary(&state.view, self.shared.kind);
            state.generation
        };
        if !query.is_empty() {
            self.run(generation, None, None);
        }
        self.shared.tell();
    }

    /// The next results of a source.
    pub fn more(&self, source_id: &str) {
        let (generation, page_key) = {
            let mut state = lock(&self.shared.state);
            let generation = state.generation;
            let Some(group) = (state.view.groups.iter_mut()).find(|g| g.source_id == source_id)
            else {
                return;
            };
            let Some(page_key) = group.next_page_key.clone().filter(|_| !group.loading_more) else {
                return;
            };
            group.loading_more = true;
            (generation, page_key)
        };
        self.run(generation, Some(source_id.to_owned()), Some(page_key));
        self.shared.tell();
    }

    fn run(&self, generation: u64, source: Option<String>, page_key: Option<String>) {
        let weak = Arc::downgrade(&self.shared);
        let shared = &self.shared;
        let api = shared.api();
        let copy = shared.copy.clone();
        let library = shared.library.clone();
        let kind = shared.kind;
        let asked = lock(&shared.state).asked.clone();
        let future = async move {
            let result = async {
                let api = api?;
                // What is searched would reach the server in clear.
                if api.is_encrypted() {
                    return Err(not_encrypted());
                }
                if source.is_none() {
                    // What the library has, to mark it.
                    let owned = owned_titles(&copy, &library, kind).await;
                    let Some(shared) = weak.upgrade() else {
                        return Ok(());
                    };
                    let mut state = lock(&shared.state);
                    if state.generation != generation {
                        return Ok(());
                    }
                    state.owned = owned;
                }
                let (mut name, mut people) = (None, None);
                let mut book = BookSearch::default();
                match asked {
                    Asked::Nothing => {}
                    Asked::Name(typed) => name = Some(typed),
                    Asked::Person(person) => people = Some(vec![*person]),
                    Asked::Book(asked) => {
                        name = BookSearch::value(&asked.title);
                        book = asked;
                    }
                }
                let sources: Vec<String> = source.iter().cloned().collect();
                let mut stream = match kind {
                    LookupKind::Book => {
                        let ids = BookSearch::value(&book.isbn13).map(|isbn13| {
                            let mut ids = RsIds::default();
                            ids.set("isbn13", isbn13);
                            ids
                        });
                        let lookup = RsLookupBook {
                            name,
                            author: BookSearch::value(&book.author),
                            ids,
                            people,
                            page_key,
                            ..Default::default()
                        };
                        api.search_books_stream(&lookup, &sources).await?
                    }
                    LookupKind::Movie => {
                        let lookup = RsLookupMovie {
                            name,
                            people,
                            page_key,
                            ..Default::default()
                        };
                        api.search_movies_stream(&lookup, &sources).await?
                    }
                    LookupKind::Show => {
                        let lookup = RsLookupSerie {
                            name,
                            people,
                            page_key,
                            ..Default::default()
                        };
                        api.search_series_stream(&lookup, &sources).await?
                    }
                };
                while let Some(event) = stream.next().await {
                    let event = event?;
                    let Some(shared) = weak.upgrade() else {
                        return Ok(());
                    };
                    {
                        let mut state = lock(&shared.state);
                        if state.generation != generation {
                            return Ok(());
                        }
                        let state = &mut *state;
                        apply(&mut state.view, &state.owned, event);
                        state.view.summary = summary(&state.view, shared.kind);
                    }
                    shared.tell();
                }
                Ok::<_, Error>(())
            }
            .await;
            let Some(shared) = weak.upgrade() else {
                return;
            };
            {
                let mut state = lock(&shared.state);
                if state.generation != generation {
                    return;
                }
                let view = &mut state.view;
                match &source {
                    Some(source) => {
                        if let Some(group) = view.groups.iter_mut().find(|g| &g.source_id == source)
                        {
                            group.loading_more = false;
                            if result.is_err() {
                                group.next_page_key = None;
                                group.has_more = false;
                            }
                        }
                    }
                    None => {
                        view.searching = false;
                        if let Err(error) = result {
                            view.error = Some(error.to_string());
                        }
                    }
                }
                view.summary = summary(view, shared.kind);
            }
            shared.tell();
        };
        let task = spawn(self.shared.copy.runtime().as_ref(), Box::pin(future));
        lock(&self.shared.state).tasks.push(task);
    }

    /// The bytes of a result's poster image, through the server's plugins.
    pub async fn poster(&self, key: &str) -> Result<Vec<u8>> {
        let request = (lock(&self.shared.state).view.result(key))
            .and_then(|result| result.poster.clone())
            .ok_or_else(|| Error::malformed("this result has no poster", None))?;
        self.shared.api()?.process_request_bytes(&request).await
    }

    /// Adds a result to the library (a book with its tags, people and series, made
    /// when the library lacks them; a movie or a show as its source gives it, the
    /// server completing it), and gives its id once the copy has it. One the library
    /// has already, or added before, gives its id without adding it again. The
    /// result's [`LookupResult::add`] follows it.
    pub async fn add(&self, key: &str) -> Result<String> {
        // The same title being added from another source: this one waits for it, then
        // opens it (or adds it, if that add failed).
        let (item, ids) = loop {
            let ended = self.shared.added.notified();
            // The lock ends before waiting.
            let started = {
                let mut state = lock(&self.shared.state);
                let State { view, adding, .. } = &mut *state;
                let Some(result) = view.result_mut(key) else {
                    return Err(Error::malformed("this result is gone", None));
                };
                if let (_, LookupAdd::Added(id)) | (Some(id), _) = (&result.existing, &result.add) {
                    return Ok(id.clone());
                }
                result.add = LookupAdd::Adding;
                let ids = result.item.ids();
                let free = !adding.iter().any(|other| !other.is_disjoint(&ids));
                if free {
                    adding.push(ids.clone());
                }
                free.then(|| (result.item.clone(), ids))
            };
            if let Some(started) = started {
                break started;
            }
            // Dropped while waiting: its result is no longer being added.
            let _waiting = UnderWay {
                shared: &self.shared,
                key,
                ids: None,
            };
            self.shared.tell();
            ended.await;
        };
        // Dropped before it ends: the title is free for another add.
        let under_way = UnderWay {
            shared: &self.shared,
            key,
            ids: Some(ids.clone()),
        };
        self.shared.tell();
        let created = async {
            let api = self.shared.api()?;
            // Its names would go in clear, and the server matches people and tags by
            // name: not in an encrypted library ([`super::books::BookAccess::lookup`]).
            if api.is_encrypted() {
                return Err(not_encrypted());
            }
            let (id, created_ids) = match &item {
                Found::Book(item) => {
                    // The server answers with the library's book when it has it already.
                    let book = match whole(&api, item).await {
                        Some(full) if !RsIds::is_id(&full.item.id) => full,
                        full => {
                            let book =
                                full.map_or_else(|| item.clone(), |full| completed(full, item));
                            // Its id is the source's: the server keeps it among its ids.
                            api.create_book(&book, true, true, true).await?
                        }
                    };
                    (book.item.id.clone(), external_ids(&book.item))
                }
                Found::Movie(movie) => {
                    let movie = ItemWithRelations {
                        item: movie.clone(),
                        relations: None,
                    };
                    let created = api.create_movie(&movie).await?.item;
                    (created.id.clone(), title_ids(created.into()))
                }
                Found::Show(serie) => {
                    let serie = ItemWithRelations {
                        item: serie.clone(),
                        relations: None,
                    };
                    let created = api.create_serie(&serie).await?.item;
                    (created.id.clone(), title_ids(created.into()))
                }
            };
            // The library has it now, before the copy does: the same title from another
            // source, on this page or the next ones, opens it instead of adding it
            // again, even if this add is given up on while it waits for the copy.
            self.owns(&ids, &id, created_ids);
            in_copy(
                &self.shared.copy,
                &self.shared.library,
                self.shared.kind,
                &id,
            )
            .await;
            Ok::<_, Error>(id)
        }
        .await;
        let outcome = match &created {
            Ok(id) => LookupAdd::Added(id.clone()),
            Err(error) => LookupAdd::Failed(error.to_string()),
        };
        let mut state = lock(&self.shared.state);
        if let Some(result) = state.view.result_mut(key) {
            result.add = outcome;
        }
        drop(state);
        // An add waiting for this one goes on.
        drop(under_way);
        created
    }

    /// The library has the title `id`, found with `ids`, created with `created`: the
    /// results naming one of these ids are its.
    fn owns(&self, ids: &HashSet<String>, id: &str, created: HashSet<String>) {
        let mut ids = ids.clone();
        ids.extend(created);
        if ids.is_empty() {
            return;
        }
        let mut state = lock(&self.shared.state);
        state.view.mark_existing(id, &ids);
        state.owned.push((id.to_owned(), ids));
    }

    /// A result's page before it is added, as the library's book page shows it (its
    /// authors, series, tags, facts; no files): what its source gives of it, the one
    /// [`Self::add`] adds. Its book's id is the source's (`ol:2`): the server searches
    /// its files by it, which can be previewed, not added (they join a book). A book's
    /// only: a movie or a show found has no page.
    pub async fn found_page(&self, key: &str) -> Result<BookPage> {
        let item = {
            let state = lock(&self.shared.state);
            let result = (state.view.result(key))
                .ok_or_else(|| Error::malformed("this result is gone", None))?;
            match &result.item {
                Found::Book(item) => item.clone(),
                _ => return Err(Error::malformed("only a book found has a page", None)),
            }
        };
        let api = self.shared.api()?;
        let book = match whole(&api, &item).await {
            Some(full) => completed(full, &item),
            None => item,
        };
        Ok(found_page(book))
    }
}

/// Waits until the copy has a title just created (the server's event, or the sync asked
/// here, brings it), [`IN_COPY_WAIT`] at most: its page reads it there.
pub(super) async fn in_copy(copy: &ServerCopy, library: &str, kind: LookupKind, id: &str) {
    copy.mirror().sync_library(library);
    let runtime = copy.runtime();
    let tries = IN_COPY_WAIT.as_millis() / IN_COPY_STEP.as_millis();
    for _ in 0..tries {
        let there = match kind {
            LookupKind::Book => copy.book(library, id).await.ok().flatten().is_some(),
            LookupKind::Movie => copy.movie(library, id).await.ok().flatten().is_some(),
            LookupKind::Show => copy.serie(library, id).await.ok().flatten().is_some(),
        };
        if there {
            return;
        }
        runtime.sleep(IN_COPY_STEP).await;
    }
}

/// An add under way, of the result `key`: dropped (ended, or the caller gave up on
/// it), its result is no longer marked as being added, and with `ids` (the add that
/// reserved its book) an add of the same book waiting for it goes on. Never dropped
/// while the state is locked.
struct UnderWay<'a> {
    shared: &'a Shared,
    key: &'a str,
    ids: Option<HashSet<String>>,
}

impl Drop for UnderWay<'_> {
    fn drop(&mut self) {
        let mut state = lock(&self.shared.state);
        if let Some(ids) = &self.ids
            && let Some(ix) = state.adding.iter().position(|other| other == ids)
        {
            state.adding.swap_remove(ix);
        }
        if let Some(result) = state.view.result_mut(self.key)
            && result.add == LookupAdd::Adding
        {
            result.add = LookupAdd::Idle;
        }
        drop(state);
        if self.ids.is_some() {
            self.shared.added.notify_waiters();
        }
        self.shared.tell();
    }
}

/// A result's whole book: a search gives a summary of it; its source, asked by its
/// id, gives all of it (its type, tags and people), as the web app adds it. `None`
/// when it cannot say.
async fn whole(
    api: &LibraryApi,
    found: &ItemWithRelations<Book>,
) -> Option<ItemWithRelations<Book>> {
    match RsIds::is_id(&found.item.id) {
        true => api.get_book(&found.item.id).await.ok(),
        false => None,
    }
}

/// The page of a book found: its relations hold its people, tags and series in
/// full, which the page reads as the library's.
fn found_page(mut book: ItemWithRelations<Book>) -> BookPage {
    let relations = book.relations.get_or_insert_with(Default::default);
    let tags = relations.tags_details.clone().unwrap_or_default();
    if relations.tags.as_ref().is_none_or(Vec::is_empty) {
        relations.tags = Some(
            (tags.iter())
                .map(|tag| MediaItemReference {
                    id: tag.id.clone(),
                    conf: None,
                    model: None,
                })
                .collect(),
        );
    }
    let series = relations.series_details.clone().unwrap_or_default();
    let people = (relations.people_details.iter().flatten())
        .map(|person| person.person.clone())
        .collect();
    if book.item.serie_ref.is_none() {
        book.item.serie_ref = series.first().map(|serie| serie.id.clone());
    }
    let links = FileLinks::default();
    book_page(book, Vec::new(), &tags, people, series, Vec::new(), &links)
}

/// The book its source gave by id, with what only the search gave (a cover, its
/// authors) when it lacks it.
fn completed(
    mut full: ItemWithRelations<Book>,
    found: &ItemWithRelations<Book>,
) -> ItemWithRelations<Book> {
    let Some(found) = &found.relations else {
        return full;
    };
    let relations = full.relations.get_or_insert_with(Default::default);
    fn or_found<T: Clone>(field: &mut Option<Vec<T>>, found: &Option<Vec<T>>) {
        if field.as_ref().is_none_or(Vec::is_empty) {
            field.clone_from(found);
        }
    }
    or_found(&mut relations.people_details, &found.people_details);
    or_found(&mut relations.tags_details, &found.tags_details);
    or_found(&mut relations.series_details, &found.series_details);
    or_found(&mut relations.ext_images, &found.ext_images);
    full
}

/// How long [`Lookup::add`] waits for the copy to have the title it created, and how
/// often it looks.
const IN_COPY_WAIT: Duration = Duration::from_secs(5);
const IN_COPY_STEP: Duration = Duration::from_millis(100);

/// The external ids of the library's titles of `kind`, by id. Nothing when the copy
/// cannot be read: no result is marked.
async fn owned_titles(
    copy: &ServerCopy,
    library: &str,
    kind: LookupKind,
) -> Vec<(String, HashSet<String>)> {
    let owned: Vec<(String, HashSet<String>)> = match kind {
        LookupKind::Book => (copy.books(library).await.unwrap_or_default().into_iter())
            .map(|book| (book.item.id.clone(), external_ids(&book.item)))
            .collect(),
        LookupKind::Movie => (copy.movies(library).await.unwrap_or_default().into_iter())
            .map(|movie| (movie.item.id.clone(), title_ids(movie.item.into())))
            .collect(),
        LookupKind::Show => (copy.series(library).await.unwrap_or_default().into_iter())
            .map(|serie| (serie.item.id.clone(), title_ids(serie.item.into())))
            .collect(),
    };
    (owned.into_iter())
        .filter(|(_, ids)| !ids.is_empty())
        .collect()
}

/// A movie's or a show's ids in its sources ("imdb:…", "tmdb:…").
pub(super) fn title_ids(ids: RsIds) -> HashSet<String> {
    ids.as_all_external_ids().into_iter().collect()
}

/// A book's ids in its sources ("isbn13:…"), not its place in a series.
fn external_ids(book: &Book) -> HashSet<String> {
    let ids: RsIds = book.clone().into();
    (ids.as_all_external_ids().into_iter())
        .filter(|id| !id.starts_with("volume:") && !id.starts_with("chapter:"))
        .collect()
}

/// Adds a search event to the view: a new source's group, or more of a source's.
fn apply(view: &mut LookupView, owned: &[(String, HashSet<String>)], event: SearchResultGroup) {
    let mut results: Vec<LookupResult> = (event.data.results.into_iter())
        .filter_map(|found| lookup_result(&event.source_id, owned, found))
        .collect();
    // Its exact matches first, in the source's order.
    results.sort_by_key(|result| !result.exact);
    let next_page_key = event.data.next_page_key;
    let has_more = next_page_key.is_some();
    match (view.groups.iter_mut()).find(|g| g.source_id == event.source_id) {
        Some(group) => {
            for result in results {
                if !group.results.iter().any(|r| r.key == result.key) {
                    group.results.push(result);
                }
            }
            group.next_page_key = next_page_key;
            group.has_more = has_more;
            group.loading_more = false;
        }
        None if results.is_empty() => {}
        None => view.groups.push(LookupGroup {
            name: source_label(&event.source_name),
            source_id: event.source_id,
            results,
            has_more,
            loading_more: false,
            next_page_key,
        }),
    }
}

fn lookup_result(
    source: &str,
    owned: &[(String, HashSet<String>)],
    found: RsLookupMetadataResultWrapper,
) -> Option<LookupResult> {
    let relations = found.relations.unwrap_or_default();
    let mut meta = Vec::new();
    let mut authors = Vec::new();
    let (id, title, year, overview, item) = match found.metadata {
        RsLookupMetadataResult::Book(book) => {
            authors = (relations.people_details.iter().flatten())
                .map(|credit| credit.person.name.clone())
                .filter(|name| !name.trim().is_empty())
                .collect();
            meta.extend(book.year.map(|year| year.to_string()));
            meta.extend(book.kind.as_ref().and_then(book_type_label));
            meta.extend((book.pages.filter(|p| *p > 0)).map(|p| match p {
                1 => "1 page".to_owned(),
                p => format!("{p} pages"),
            }));
            let item = Found::Book(ItemWithRelations {
                item: book.clone(),
                relations: Some(relations.clone()),
            });
            let year = book.year.map(|year| year.to_string());
            (book.id, book.name, year, book.overview, item)
        }
        RsLookupMetadataResult::Movie(movie) => {
            meta.extend(movie.year.map(|year| year.to_string()));
            meta.extend((movie.duration.filter(|d| *d > 0)).map(|d| text::runtime(u64::from(d))));
            let year = movie.year.map(|year| year.to_string());
            let (id, name, overview) =
                (movie.id.clone(), movie.name.clone(), movie.overview.clone());
            (id, name, year, overview, Found::Movie(movie))
        }
        RsLookupMetadataResult::Serie(serie) => {
            meta.extend(serie.year.map(|year| year.to_string()));
            meta.extend(serie.status.as_ref().and_then(status_label));
            let year = serie.year.map(|year| year.to_string());
            let (id, name, overview) =
                (serie.id.clone(), serie.name.clone(), serie.overview.clone());
            (id, name, year, overview, Found::Show(serie))
        }
        _ => return None,
    };
    let ids = item.ids();
    let existing = (owned.iter())
        .find(|(_, owned)| !owned.is_disjoint(&ids))
        .map(|(id, _)| id.clone());
    let poster = (relations.ext_images.iter().flatten())
        .next()
        .map(|image| image.url.clone());
    // The source's id, else its name: the same title again on a later page is one.
    let key = match id.is_empty() {
        true => format!("{source}|{title}|{year:?}"),
        false => format!("{source}|{id}"),
    };
    Some(LookupResult {
        key,
        title,
        subtitle: authors.join(", "),
        meta: meta.join(" · "),
        overview: overview.filter(|o| !o.trim().is_empty()),
        exact: found.match_type.is_some_and(|m| {
            matches!(m, RsLookupMatchType::ExactId | RsLookupMatchType::ExactText)
        }),
        poster,
        existing,
        add: LookupAdd::Idle,
        item,
    })
}

fn summary(view: &LookupView, kind: LookupKind) -> String {
    let what = match kind {
        LookupKind::Book => "books",
        LookupKind::Movie => "movies",
        LookupKind::Show => "shows",
    };
    let count: usize = view.groups.iter().map(|g| g.results.len()).sum();
    let sources = view.groups.len();
    match (count, view.searching) {
        _ if view.query.is_empty() => String::new(),
        (0, true) => "Searching…".to_owned(),
        (0, false) if view.error.is_some() => "The search failed.".to_owned(),
        (0, false) => format!("No {what} found."),
        (count, _) => {
            let results = match count {
                1 => "1 result".to_owned(),
                count => format!("{count} results"),
            };
            let from = match sources {
                1 => "1 source".to_owned(),
                sources => format!("{sources} sources"),
            };
            format!("{results} from {from}")
        }
    }
}
