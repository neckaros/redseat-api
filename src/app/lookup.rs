//! Titles found online by a library's metadata sources (the server's lookup plugins),
//! to add one to the library: "Add book".
//!
//! [`Lookup`] searches what the user types ([`Lookup::search`]) and holds what it
//! found, grouped by source in the order they answer, the exact matches of each
//! source first (`match_type`), and more results of a source on demand
//! ([`Lookup::more`]). Each result has its title, its authors, a meta line and a
//! poster ([`Lookup::poster`]); one the library has already is marked with its id
//! ([`LookupResult::existing`]). [`Lookup::add`] creates the title with its tags,
//! people and series (made when the library lacks them) and gives its id once the local copy has it.
//!
//! Books only for now: movies and shows take the same state later
//! ([`LookupKind`]). The app reads [`Lookup::view`] and reads it again when the
//! listener is called.

#[cfg(test)]
mod tests;

use std::collections::HashSet;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures_util::StreamExt as _;
use tokio::sync::Notify;

use super::ServerCopy;
use super::books::{BookPage, book_page, book_type_label};
use super::sources::source_label;
use crate::error::{Error, Result};
use crate::library::LibraryApi;
use crate::mirror::FileLinks;
use crate::mirror::runtime::{Task, spawn};
use crate::types::ItemWithRelations;
use crate::types::book::Book;
use crate::types::media::MediaItemReference;
use crate::types::rs_ids::RsIds;
use rs_plugin_common_interfaces::lookup::{
    RsLookupBook, RsLookupMatchType, RsLookupMetadataResult, RsLookupMetadataResultWrapper,
    SearchResultGroup,
};
use rs_plugin_common_interfaces::request::RsRequest;

/// What a [`Lookup`] searches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LookupKind {
    Book,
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
    /// Its authors: "Brandon Sanderson, Jim Butcher".
    pub subtitle: String,
    /// "2012 · Manga · 480 pages".
    pub meta: String,
    pub overview: Option<String>,
    /// The source found it by its id or its exact name.
    pub exact: bool,
    /// Its poster, read with [`Lookup::poster`].
    pub poster: Option<RsRequest>,
    /// The library has it already: its id.
    pub existing: Option<String>,
    pub add: LookupAdd,
    item: ItemWithRelations<Book>,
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
    /// What was searched; empty before a search.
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

    /// The results naming one of `ids`: the library's book `book`.
    fn mark_existing(&mut self, book: &str, ids: &HashSet<String>) {
        let results = (self.groups.iter_mut()).flat_map(|group| group.results.iter_mut());
        for result in results {
            if result.existing.is_none() && !external_ids(&result.item.item).is_disjoint(ids) {
                result.existing = Some(book.to_owned());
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
    /// Told when an add ends: an add of the same book waits for it.
    added: Notify,
}

#[derive(Default)]
struct State {
    view: LookupView,
    tasks: Vec<Task>,
    /// Bumped by each new search: an older one's results do not land.
    generation: u64,
    /// The external ids of the library's titles, by id, read at each search.
    owned: Vec<(String, HashSet<String>)>,
    /// The external ids of the books being added.
    adding: Vec<HashSet<String>>,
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
        let query = typed.trim().to_owned();
        let generation = {
            let mut state = lock(&self.shared.state);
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
        let query = lock(&shared.state).view.query.clone();
        let future = async move {
            let result = async {
                let api = api?;
                if source.is_none() {
                    // What the library has, to mark it.
                    let owned = owned_books(&copy, &library).await;
                    let Some(shared) = weak.upgrade() else {
                        return Ok(());
                    };
                    let mut state = lock(&shared.state);
                    if state.generation != generation {
                        return Ok(());
                    }
                    state.owned = owned;
                }
                let lookup = RsLookupBook {
                    name: Some(query),
                    page_key,
                    ..Default::default()
                };
                let sources: Vec<String> = source.iter().cloned().collect();
                let mut stream = api.search_books_stream(&lookup, &sources).await?;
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

    /// Adds a result to the library with its tags, people and series (made when the
    /// library lacks them), and gives its id once the copy has it. One the library has already, or added
    /// before, gives its id without adding it again. The result's
    /// [`LookupResult::add`] follows it.
    pub async fn add(&self, key: &str) -> Result<String> {
        // The same book being added from another source: this one waits for it, then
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
                let ids = external_ids(&result.item.item);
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
        // Dropped before it ends: the book is free for another add.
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
                return Err(Error::transport(
                    "Books found online can't be added to an encrypted library yet.",
                ));
            }
            // The server answers with the library's book when it has it already.
            let book = match whole(&api, &item).await {
                Some(full) if !RsIds::is_id(&full.item.id) => full,
                full => {
                    let book = full.map_or_else(|| item.clone(), |full| completed(full, &item));
                    // Its id is the source's: the server keeps it among its ids.
                    api.create_book(&book, true, true, true).await?
                }
            };
            // The library has it now, before the copy does: the same book from another
            // source, on this page or the next ones, opens it instead of adding it
            // again, even if this add is given up on while it waits for the copy.
            self.owns(&ids, &book);
            self.in_copy(&book.item.id).await;
            Ok::<_, Error>(book)
        }
        .await;
        let outcome = match &created {
            Ok(book) => LookupAdd::Added(book.item.id.clone()),
            Err(error) => LookupAdd::Failed(error.to_string()),
        };
        let mut state = lock(&self.shared.state);
        if let Some(result) = state.view.result_mut(key) {
            result.add = outcome;
        }
        drop(state);
        // An add waiting for this one goes on.
        drop(under_way);
        created.map(|book| book.item.id)
    }

    /// The library has `book`, found with `ids`: the results naming one of its ids are
    /// its.
    fn owns(&self, ids: &HashSet<String>, book: &ItemWithRelations<Book>) {
        let mut ids = ids.clone();
        ids.extend(external_ids(&book.item));
        if ids.is_empty() {
            return;
        }
        let mut state = lock(&self.shared.state);
        state.view.mark_existing(&book.item.id, &ids);
        state.owned.push((book.item.id.clone(), ids));
    }

    /// A result's page before it is added, as the library's book page shows it (its
    /// authors, series, tags, facts; no files): what its source gives of it, the one
    /// [`Self::add`] adds. Its book's id is the source's (`ol:2`): the server searches
    /// its files by it, which can be previewed, not added (they join a book).
    pub async fn found_page(&self, key: &str) -> Result<BookPage> {
        let item = {
            let state = lock(&self.shared.state);
            let result = (state.view.result(key))
                .ok_or_else(|| Error::malformed("this result is gone", None))?;
            result.item.clone()
        };
        let api = self.shared.api()?;
        let book = match whole(&api, &item).await {
            Some(full) => completed(full, &item),
            None => item,
        };
        Ok(found_page(book))
    }

    /// Waits until the copy has a book just created (the server's event, or the sync
    /// asked here, brings it), [`IN_COPY_WAIT`] at most: its page reads it there.
    async fn in_copy(&self, id: &str) {
        let (copy, library) = (&self.shared.copy, &self.shared.library);
        copy.mirror().sync_library(library);
        let runtime = copy.runtime();
        let tries = IN_COPY_WAIT.as_millis() / IN_COPY_STEP.as_millis();
        for _ in 0..tries {
            if copy.book(library, id).await.ok().flatten().is_some() {
                return;
            }
            runtime.sleep(IN_COPY_STEP).await;
        }
    }
}

/// The book its source gave by id, with what only the search gave (a cover, its
/// authors) when it lacks it.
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

/// How long [`Lookup::add`] waits for the copy to have the book it created, and how
/// often it looks.
const IN_COPY_WAIT: Duration = Duration::from_secs(5);
const IN_COPY_STEP: Duration = Duration::from_millis(100);

/// The external ids of the library's books, by id. Nothing when the copy cannot be
/// read: no result is marked.
async fn owned_books(copy: &ServerCopy, library: &str) -> Vec<(String, HashSet<String>)> {
    let books = copy.books(library).await.unwrap_or_default();
    (books.into_iter())
        .map(|book| (book.item.id.clone(), external_ids(&book.item)))
        .filter(|(_, ids)| !ids.is_empty())
        .collect()
}

/// A book's ids in its sources ("isbn13:…"), not its place in a series.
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
    let RsLookupMetadataResult::Book(book) = found.metadata else {
        return None;
    };
    let relations = found.relations.unwrap_or_default();
    let ids = external_ids(&book);
    let existing = (owned.iter())
        .find(|(_, owned)| !owned.is_disjoint(&ids))
        .map(|(id, _)| id.clone());
    let authors: Vec<&str> = (relations.people_details.iter().flatten())
        .map(|credit| credit.person.name.as_str())
        .filter(|name| !name.trim().is_empty())
        .collect();
    let mut meta = Vec::new();
    meta.extend(book.year.map(|year| year.to_string()));
    meta.extend(book.kind.as_ref().and_then(book_type_label));
    meta.extend((book.pages.filter(|p| *p > 0)).map(|p| match p {
        1 => "1 page".to_owned(),
        p => format!("{p} pages"),
    }));
    let poster = (relations.ext_images.iter().flatten())
        .next()
        .map(|image| image.url.clone());
    // The source's id, else its name: the same book again on a later page is one.
    let key = match book.id.is_empty() {
        true => format!("{source}|{}|{:?}", book.name, book.year),
        false => format!("{source}|{}", book.id),
    };
    Some(LookupResult {
        key,
        title: book.name.clone(),
        subtitle: authors.join(", "),
        meta: meta.join(" · "),
        overview: book.overview.clone().filter(|o| !o.trim().is_empty()),
        exact: found.match_type.is_some_and(|m| {
            matches!(m, RsLookupMatchType::ExactId | RsLookupMatchType::ExactText)
        }),
        poster,
        existing,
        add: LookupAdd::Idle,
        item: ItemWithRelations {
            item: book,
            relations: Some(relations),
        },
    })
}

fn summary(view: &LookupView, kind: LookupKind) -> String {
    let what = match kind {
        LookupKind::Book => "books",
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
