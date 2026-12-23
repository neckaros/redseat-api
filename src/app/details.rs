//! A media's details panel, as the web app's `ZoomBoxDetail.svelte` shows it: its
//! name, rating, description, dates, info rows, place and origin, its relations as
//! chips (people, series, movie, book, tags), what the "Add" field offers, its faces,
//! and what the user may change. Plus what a viewer needs to know about a media before
//! reading its file.
//!
//! The changes the panel makes go through the copy's action queue (offline too):
//! [`add_action`], [`remove_action`] and [`paste_tags_action`] give the [`Action`] of a
//! relation chip ([`book_add_choices`], [`book_add_action`] and [`book_remove_action`]
//! for a book's page), and the panel builds the others itself (`MediaRename`,
//! `MediaDescription`, `MediaCreated`, `MediaLocation`, `MediaRating`...). Faces, the
//! "AI tag", a refresh and image uploads are calls on the server
//! ([`crate::LibraryApi`]). The account that posted a media ([`OriginAccount`]) can be
//! made a person (`ServerCopy::create_person`, online) or added to one
//! ([`OriginAccount::add_to_person`], through the queue): the server tags its medias.

use std::collections::{HashMap, HashSet};

use crate::library::MediaItem;
#[cfg(feature = "mirror")]
use crate::mirror::Action;
#[cfg(feature = "mirror")]
use crate::mirror::PersonChange;
use crate::types::book::Book;
use crate::types::library::{LibraryRole, ServerLibraryForRead};
use crate::types::media::{FaceEmbedding, FileType, Media};
#[cfg(feature = "mirror")]
use crate::types::media::{FileEpisode, MediaItemReference};
use crate::types::movie::Movie;
use crate::types::person::{Person, PersonForAdd};
use crate::types::serie::Serie;
use crate::types::tag::{Tag, TagForUpdate};
use rs_plugin_common_interfaces::url::{RsLink, RsLinkType};

use super::filter::{Candidate, Found, best, fold, words_rank};
use super::text;

/// A library's items of one kind, sorted by name (without case or accents), with an
/// index by id.
/// The order of a library's items by name, without case or accents, then id: of their
/// names as read, which the copy cannot order in an encrypted library.
pub(super) fn sort_by_name<T>(list: &mut [T], id: fn(&T) -> &str, name: fn(&T) -> &str) {
    list.sort_by_cached_key(|item| (fold(name(item)), name(item).to_owned(), id(item).to_owned()));
}

#[derive(Debug, Clone, PartialEq)]
struct Items<T> {
    list: Vec<T>,
    index: HashMap<String, usize>,
}

impl<T> Default for Items<T> {
    fn default() -> Self {
        Items {
            list: Vec::new(),
            index: HashMap::new(),
        }
    }
}

impl<T> Items<T> {
    fn new(mut list: Vec<T>, id: fn(&T) -> &str, name: fn(&T) -> &str) -> Self {
        sort_by_name(&mut list, id, name);
        let index = (list.iter().enumerate())
            .map(|(at, item)| (id(item).to_owned(), at))
            .collect();
        Items { list, index }
    }

    fn get(&self, id: &str) -> Option<&T> {
        self.index.get(id).and_then(|at| self.list.get(*at))
    }
}

/// Names of a library's items by id (decrypted by `ServerCopy::names`): medias name
/// them by id only. Keeps the items whole, for their images (`posterv`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Names {
    people: Items<Person>,
    tags: Items<Tag>,
    series: Items<Serie>,
    movies: Items<Movie>,
    books: Items<Book>,
}

impl Names {
    pub fn new(
        people: Vec<Person>,
        tags: Vec<Tag>,
        series: Vec<Serie>,
        movies: Vec<Movie>,
        books: Vec<Book>,
    ) -> Self {
        Names {
            people: Items::new(people, |p| &p.id, |p| &p.name),
            tags: Items::new(tags, |t| &t.id, |t| &t.name),
            series: Items::new(series, |s| &s.id, |s| &s.name),
            movies: Items::new(movies, |m| &m.id, |m| &m.name),
            books: Items::new(books, |b| &b.id, |b| &b.name),
        }
    }

    pub fn person(&self, id: &str) -> Option<&str> {
        self.people.get(id).map(|p| p.name.as_str())
    }

    pub fn tag(&self, id: &str) -> Option<&str> {
        self.tags.get(id).map(|t| t.name.as_str())
    }

    pub fn serie(&self, id: &str) -> Option<&str> {
        self.series.get(id).map(|s| s.name.as_str())
    }

    pub fn movie(&self, id: &str) -> Option<&str> {
        self.movies.get(id).map(|m| m.name.as_str())
    }

    pub fn book(&self, id: &str) -> Option<&str> {
        self.books.get(id).map(|b| b.name.as_str())
    }

    /// The name of an item of `kind`.
    pub fn name(&self, kind: RelationKind, id: &str) -> Option<&str> {
        match kind {
            RelationKind::Person => self.person(id),
            RelationKind::Tag => self.tag(id),
            RelationKind::Serie => self.serie(id),
            RelationKind::Movie => self.movie(id),
            RelationKind::Book => self.book(id),
        }
    }

    pub fn person_item(&self, id: &str) -> Option<&Person> {
        self.people.get(id)
    }

    pub fn tag_item(&self, id: &str) -> Option<&Tag> {
        self.tags.get(id)
    }

    pub fn serie_item(&self, id: &str) -> Option<&Serie> {
        self.series.get(id)
    }

    pub fn movie_item(&self, id: &str) -> Option<&Movie> {
        self.movies.get(id)
    }

    pub fn book_item(&self, id: &str) -> Option<&Book> {
        self.books.get(id)
    }

    /// The library's people, by name.
    pub fn people(&self) -> impl Iterator<Item = &Person> {
        self.people.list.iter()
    }

    /// What a person picker offers for `typed` (assigning a face): the people whose
    /// name matches, ranked like [`add_choices`], `limit` at most. Nothing typed: the
    /// first `limit` people by name.
    pub fn person_choices(&self, typed: &str, limit: usize) -> Vec<AddChoice> {
        let people = (self.people.list.iter())
            .map(|p| (p.id.as_str(), Candidate::new(&p.name, p.alt.as_ref())));
        if typed.trim().is_empty() {
            return (people.take(limit))
                .map(|(id, p)| choice(RelationKind::Person, id, p.name, None))
                .collect();
        }
        ranked(RelationKind::Person, people, typed, limit, |_| false)
    }

    /// The names of every item of `kind`.
    fn names_of(&self, kind: RelationKind) -> Vec<&str> {
        fn names<T>(items: &Items<T>, name: fn(&T) -> &str) -> Vec<&str> {
            items.list.iter().map(name).collect()
        }
        match kind {
            RelationKind::Person => names(&self.people, |p| &p.name),
            RelationKind::Tag => names(&self.tags, |t| &t.name),
            RelationKind::Serie => names(&self.series, |s| &s.name),
            RelationKind::Movie => names(&self.movies, |m| &m.name),
            RelationKind::Book => names(&self.books, |b| &b.name),
        }
    }
}

/// One row of the details: a label and its value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Detail {
    pub label: &'static str,
    pub value: String,
}

/// What a media is linked to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RelationKind {
    Person,
    Tag,
    Serie,
    Movie,
    Book,
}

impl RelationKind {
    /// Every kind, in the order the "Add" field lists them.
    pub const ALL: [RelationKind; 5] = [
        RelationKind::Person,
        RelationKind::Tag,
        RelationKind::Serie,
        RelationKind::Movie,
        RelationKind::Book,
    ];

    /// What one is called: "person", "tag", "series", "movie", "book".
    pub fn name(self) -> &'static str {
        match self {
            RelationKind::Person => "person",
            RelationKind::Tag => "tag",
            RelationKind::Serie => "series",
            RelationKind::Movie => "movie",
            RelationKind::Book => "book",
        }
    }
}

/// A relation of the media, as a chip shows it.
#[derive(Debug, Clone, PartialEq)]
pub struct Chip {
    pub kind: RelationKind,
    pub id: String,
    /// The id when the name is unknown (as the web app).
    pub name: String,
    /// A series' episode ("S1 · E2", "Season 1", "Episode 2"), a tag's confidence and
    /// path ("85% · /animals").
    pub detail: Option<String>,
    /// Series only: kept to remove the right entry.
    pub season: Option<u32>,
    pub episode: Option<u32>,
}

impl Chip {
    fn new(names: &Names, kind: RelationKind, id: &str, detail: Option<String>) -> Self {
        Chip {
            kind,
            id: id.to_owned(),
            name: names.name(kind, id).unwrap_or(id).to_owned(),
            detail,
            season: None,
            episode: None,
        }
    }
}

/// A tag of the media.
#[derive(Debug, Clone, PartialEq)]
pub struct TagChip {
    pub chip: Chip,
    /// The score shown, in percent; `None` when the user set it.
    pub confidence: Option<u16>,
    /// The tagging model whose score it is (`wd-v3`, the server's
    /// `MediaItemReference::model`); `None` for a person's choice.
    pub model: Option<String>,
    /// A model's score, 100 % included: the user may validate it (add it again,
    /// without a confidence), which makes it theirs.
    pub to_validate: bool,
    /// A tag the server's model made, untouched by a person (the tag's `generated`).
    pub generated: bool,
}

/// A tag of people on the media, not a person's choice on the media itself: a tag filter
/// finds the media through them ([`MediaDetails::people_tags`]). It is taken off the
/// person, never off the media.
#[derive(Debug, Clone, PartialEq)]
pub struct PeopleTag {
    /// Its detail is the tag's path.
    pub chip: Chip,
    /// The people of the media who have it: their ids, in the media's order.
    pub people: Vec<String>,
    /// "from Alice", "from Alice and Bob", "from Alice, Bob and Carol".
    pub from: String,
}

/// The tags of the people of a media, by name, without those `own` says a person set on
/// the media itself.
fn people_tags(people: &[Chip], names: &Names, own: impl Fn(&str) -> bool) -> Vec<PeopleTag> {
    let mut tags: Vec<PeopleTag> = Vec::new();
    for chip in people {
        let person = names.person_item(&chip.id);
        for id in person.and_then(|p| p.tags.as_ref()).into_iter().flatten() {
            if own(id) {
                continue;
            }
            match tags.iter_mut().find(|tag| tag.chip.id == *id) {
                Some(tag) if tag.people.contains(&chip.id) => {}
                Some(tag) => tag.people.push(chip.id.clone()),
                None => tags.push(PeopleTag {
                    chip: person_tag(names, id),
                    people: vec![chip.id.clone()],
                    from: String::new(),
                }),
            }
        }
    }
    for tag in &mut tags {
        let people: Vec<&str> = (tag.people.iter())
            .map(|id| names.person(id).unwrap_or(id))
            .collect();
        tag.from = match people.as_slice() {
            [others @ .., last] if !others.is_empty() => {
                format!("from {} and {last}", others.join(", "))
            }
            people => format!("from {}", people.concat()),
        };
    }
    tags.sort_by_cached_key(|tag| by_name(&tag.chip));
    tags
}

/// A tag of a person as a chip: its path as the detail.
fn person_tag(names: &Names, id: &str) -> Chip {
    let path = names.tag_item(id).map(|tag| tag.path.as_str());
    Chip::new(names, RelationKind::Tag, id, tag_label(None, None, path))
}

/// The order of chips by name, without case or accents.
fn by_name(chip: &Chip) -> (String, String, String) {
    (fold(&chip.name), chip.name.clone(), chip.id.clone())
}

/// The tags of a person ([`Person::tags`]) as their page shows them, by name.
pub fn person_tags(person: &Person, names: &Names) -> Vec<Chip> {
    let mut tags: Vec<Chip> = (person.tags.iter().flatten())
        .map(|id| person_tag(names, id))
        .collect();
    tags.sort_by_cached_key(by_name);
    tags
}

/// What a person's "Add Tag" field offers for `typed`: the tags the words typed find,
/// like [`tag_choices`] (generated ones too, after the others, without the folders of
/// the AI tags), `limit` at most. Those the person has (`tags`, [`person_tags`]) are
/// marked [`AddChoice::present`]. Offer to create one when [`can_create_tag`] says so.
pub fn person_tag_choices(
    typed: &str,
    names: &Names,
    tags: &[Chip],
    limit: usize,
) -> Vec<AddChoice> {
    let mut choices = tag_choices(typed, names, &[], limit);
    for choice in &mut choices {
        choice.present = tags.iter().any(|tag| tag.id == choice.id);
    }
    choices
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DateKind {
    /// When it was made (a photo taken): `Media::created`.
    Taken,
    Added,
    Modified,
}

/// A date of the media, in Unix ms: the app writes it in the user's time zone.
#[derive(Debug, Clone, PartialEq)]
pub struct DateRow {
    pub kind: DateKind,
    /// "Taken", "Added", "Modified".
    pub label: &'static str,
    pub ms: i64,
}

/// Where a media was made.
#[derive(Debug, Clone, PartialEq)]
pub struct Place {
    pub lat: f64,
    pub long: f64,
    /// "48.85660, 2.35220".
    pub label: String,
    /// An OpenStreetMap page centred on it ([`map_url`]).
    pub map_url: String,
}

/// Where a media came from (`Media::origin`).
#[derive(Debug, Clone, PartialEq)]
pub struct Origin {
    /// The platform, or a link's host ("twitter", "example.com"), as the web app's
    /// `linkString`.
    pub label: String,
    /// A link's address, when the origin is one. Other platforms' need the server's
    /// plugins to make one.
    pub url: Option<String>,
    /// The account that posted it, when the origin names one.
    pub account: Option<OriginAccount>,
}

/// The account that posted a media, as its origin names it (`RsLink::user` and
/// `RsLink::user_name`). The server tags a media with the people who have its account
/// among their links, and gives a person the medias of an account added to them: a
/// person made of it ([`Self::person`]), or one it is added to ([`Self::add_to_person`]),
/// gets them without any change to the medias.
#[derive(Debug, Clone, PartialEq)]
pub struct OriginAccount {
    pub platform: String,
    /// Its id on the platform (its handle), as the origin has it.
    pub user: Option<String>,
    /// The name it shows.
    pub name: Option<String>,
}

impl OriginAccount {
    /// The account of `link`: `None` when it names none.
    pub fn new(link: &RsLink) -> Option<OriginAccount> {
        let text = |value: &Option<String>| {
            (value.as_deref().map(str::trim))
                .filter(|v| !v.is_empty())
                .map(str::to_owned)
        };
        // Older medias of a plain link may hold the link itself as their account.
        let user = (text(&link.user))
            .filter(|user| !user.contains("://") && !user.trim_start_matches('@').is_empty());
        let name = text(&link.user_name);
        (user.is_some() || name.is_some()).then(|| OriginAccount {
            platform: link.platform.clone(),
            user,
            name,
        })
    }

    /// Its handle, with one `@`: "@alice".
    pub fn handle(&self) -> Option<String> {
        (self.user.as_deref())
            .map(|user| user.trim_start_matches('@'))
            .filter(|user| !user.is_empty())
            .map(|user| format!("@{user}"))
    }

    /// "Alice A. (@alice)", or the one of them it has: "Alice A.", "@alice". The
    /// handle alone when the name is the handle.
    pub fn label(&self) -> String {
        match (self.name.as_deref(), self.handle()) {
            (Some(name), Some(handle))
                if !name
                    .trim_start_matches('@')
                    .eq_ignore_ascii_case(&handle[1..]) =>
            {
                format!("{name} ({handle})")
            }
            (_, Some(handle)) => handle,
            (Some(name), None) => name.to_owned(),
            (None, None) => String::new(),
        }
    }

    /// The name of a person made of it: the name it shows, else its handle.
    pub fn person_name(&self) -> String {
        (self.name.clone())
            .or_else(|| {
                self.user
                    .as_deref()
                    .map(|u| u.trim_start_matches('@').to_owned())
            })
            .unwrap_or_default()
    }

    /// The account as a link of a person: a profile on its platform, by its handle.
    /// `None` without a handle: a person cannot be given an account by its name.
    pub fn social(&self) -> Option<RsLink> {
        // A plain link's id is an address: no account of a platform.
        let platform = self.platform.trim();
        if platform.is_empty() || platform.eq_ignore_ascii_case("link") {
            return None;
        }
        Some(RsLink {
            platform: self.platform.clone(),
            kind: Some(RsLinkType::Profile),
            id: self.user.clone()?,
            ..Default::default()
        })
    }

    /// The people of `names` who have this account among their links, as the server
    /// compares accounts: on its platform (`x` is `twitter`), the case and a leading `@`
    /// aside. A client offers to make a person of an account no one has.
    pub fn people(&self, names: &Names) -> Vec<String> {
        let Some(account) = self.social() else {
            return vec![];
        };
        let key = |link: &RsLink| {
            let platform = link.platform.trim().to_lowercase();
            let platform = if platform == "x" {
                "twitter".into()
            } else {
                platform
            };
            let id = link.id.trim().trim_start_matches('@').to_lowercase();
            (platform, id)
        };
        let wanted = key(&account);
        (names.people.list.iter())
            .filter(|person| (person.socials.iter().flatten()).any(|link| key(link) == wanted))
            .map(|person| person.id.clone())
            .collect()
    }

    /// A person of this account, to create ([`super::ServerCopy::create_person`]):
    /// named as [`Self::person_name`], with the account as their link when it has a
    /// handle.
    pub fn person(&self) -> PersonForAdd {
        PersonForAdd {
            name: self.person_name(),
            socials: self.social().map(|link| vec![link]),
            ..Default::default()
        }
    }

    /// What adds the account to a person's links: queue it with
    /// [`super::ServerCopy::update_person`]. `None` without a handle ([`Self::social`]).
    #[cfg(feature = "mirror")]
    pub fn add_to_person(&self) -> Option<PersonChange> {
        Some(PersonChange {
            add_socials: Some(vec![self.social()?]),
            ..Default::default()
        })
    }
}

/// What the user may do with a media (the web app's role checks, `hasRolesAccess`:
/// admin includes write, write includes read).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Access {
    /// Change it: the write role, or the user uploaded it.
    pub edit: bool,
    /// Delete it: the admin role, or the user uploaded it.
    pub delete: bool,
    /// The admin role: detect its faces again.
    pub admin: bool,
}

/// What `user` (their id, `None` when unknown) may do with `media` in `library`. A
/// library without roles is the server admin's view (the server sends no roles to its
/// admin, who may do everything).
pub fn access(library: &ServerLibraryForRead, media: &Media, user: Option<&str>) -> Access {
    let (admin, write) = roles(library);
    let uploader = user.is_some_and(|user| media.uploader.as_deref() == Some(user));
    Access {
        edit: write || uploader,
        delete: admin || uploader,
        admin,
    }
}

/// Whether the user has the admin role in `library`, and the write role (the admin role
/// includes it).
pub(super) fn roles(library: &ServerLibraryForRead) -> (bool, bool) {
    match &library.roles {
        None => (true, true),
        Some(roles) => (
            roles.contains(&LibraryRole::Admin),
            (roles.iter()).any(|r| matches!(r, LibraryRole::Admin | LibraryRole::Write)),
        ),
    }
}

/// What the user may do with a title of a library, a movie, a show or a book (the
/// server's rules, by their role in it).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct TitleAccess {
    /// Change its values, tags and people: the admin role.
    pub edit: bool,
    /// Delete it, its files staying in the library: the write role.
    pub delete: bool,
    /// Delete it with its files (`delete_medias` of `ServerCopy::remove_title`): the
    /// admin role.
    pub delete_files: bool,
}

/// What the user may do with the titles of `library`. A library without roles is the
/// server admin's view, as for [`access`].
pub fn title_access(library: &ServerLibraryForRead) -> TitleAccess {
    let (admin, write) = roles(library);
    TitleAccess {
        edit: admin,
        delete: write,
        delete_files: admin,
    }
}

/// A media as its details panel shows it.
#[derive(Debug, Clone, PartialEq)]
pub struct MediaDetails {
    pub id: String,
    pub kind: FileType,
    pub name: String,
    /// `None` when empty.
    pub description: Option<String>,
    /// 1 to 10; `None` when not rated.
    pub rating: Option<u8>,
    /// Taken, Added, Modified: those set.
    pub dates: Vec<DateRow>,
    /// Type, Size, Dimensions, Duration, Pages, Camera, Exposure, Video, Color profile,
    /// Uploader: those set.
    pub info: Vec<Detail>,
    pub place: Option<Place>,
    pub origin: Option<Origin>,
    /// The media it was made from (`Media::original_id`).
    pub original: Option<String>,
    pub pages: Option<usize>,
    pub people: Vec<Chip>,
    pub series: Vec<Chip>,
    pub movie: Option<Chip>,
    pub book: Option<Chip>,
    /// The tags the user set (not generated), by confidence (none first, as 100 %+),
    /// then name.
    pub tags: Vec<TagChip>,
    /// The tags the server's model made, sorted alike.
    pub generated_tags: Vec<TagChip>,
    /// The tags of its people a person did not also set on it, by name. One a model
    /// scored on it is here too.
    pub people_tags: Vec<PeopleTag>,
}

impl MediaDetails {
    pub fn new(media: &MediaItem, names: &Names) -> Self {
        let item = &media.item;
        let relations = media.relations.as_ref();
        let dates = [
            (DateKind::Taken, "Taken", item.created),
            (DateKind::Added, "Added", item.added),
            (DateKind::Modified, "Modified", item.modified),
        ]
        .into_iter()
        .filter_map(|(kind, label, ms)| {
            Some(DateRow {
                kind,
                label,
                ms: ms?,
            })
        })
        .collect();
        let place = match (item.lat, item.long, map_url(item)) {
            (Some(lat), Some(long), Some(map_url)) => Some(Place {
                lat,
                long,
                label: format!("{lat:.5}, {long:.5}"),
                map_url,
            }),
            _ => None,
        };
        let people: Vec<Chip> = (relations
            .and_then(|r| r.people.as_ref())
            .into_iter()
            .flatten())
        .map(|p| Chip::new(names, RelationKind::Person, &p.id, None))
        .collect();
        let set = |id: &str| {
            let tags = relations.and_then(|r| r.tags.as_ref());
            (tags.into_iter().flatten()).any(|tag| tag.id == id && tag.model.is_none())
        };
        let people_tags = people_tags(&people, names, set);
        let series = (relations
            .and_then(|r| r.series.as_ref())
            .into_iter()
            .flatten())
        .map(|s| Chip {
            season: s.season,
            episode: s.episode,
            ..Chip::new(
                names,
                RelationKind::Serie,
                &s.id,
                episode_label(s.season, s.episode, s.episode_to),
            )
        })
        .collect();
        let first = |list: Option<&Vec<String>>| {
            list.and_then(|l| l.iter().find(|id| !id.is_empty()).cloned())
        };
        let movie = first(relations.and_then(|r| r.movies.as_ref()))
            .map(|id| Chip::new(names, RelationKind::Movie, &id, None));
        let book = first(relations.and_then(|r| r.books.as_ref()))
            .map(|id| Chip::new(names, RelationKind::Book, &id, None));
        let mut tags: Vec<TagChip> = (relations.and_then(|r| r.tags.as_ref()).into_iter())
            .flatten()
            .map(|reference| {
                let tag = names.tag_item(&reference.id);
                let path = tag.map(|t| t.path.as_str());
                TagChip {
                    chip: Chip::new(
                        names,
                        RelationKind::Tag,
                        &reference.id,
                        tag_label(reference.conf, reference.model.as_deref(), path),
                    ),
                    confidence: reference.conf,
                    model: reference.model.clone(),
                    to_validate: reference.model.is_some(),
                    generated: tag.is_some_and(|t| t.generated),
                }
            })
            .collect();
        tags.sort_by_cached_key(|t| {
            let confidence = t.confidence.unwrap_or(101);
            (
                std::cmp::Reverse(confidence),
                fold(&t.chip.name),
                t.chip.name.clone(),
            )
        });
        let (generated_tags, tags) = tags.into_iter().partition(|t| t.generated);
        MediaDetails {
            id: item.id.clone(),
            kind: item.kind.clone(),
            name: item.name.clone(),
            description: (item.description.clone()).filter(|d| !d.trim().is_empty()),
            rating: (item.rating.map(f32::round))
                .filter(|r| (1.0..=10.0).contains(r))
                .map(|r| r as u8),
            dates,
            info: info(item),
            place,
            origin: item.origin.as_ref().map(origin),
            original: item.original_id.clone().filter(|id| !id.is_empty()),
            pages: item.pages.filter(|p| *p > 0),
            people,
            series,
            movie,
            book,
            tags,
            generated_tags,
            people_tags,
        }
    }
}

/// A series entry's episode: "S1 · E2" ("S1 · E2–E4" for several), "Season 1",
/// "Episode 2".
fn episode_label(season: Option<u32>, episode: Option<u32>, to: Option<u32>) -> Option<String> {
    let episode = episode.map(|e| match to.filter(|to| *to > e) {
        Some(to) => (format!("E{e}–E{to}"), format!("Episodes {e}–{to}")),
        None => (format!("E{e}"), format!("Episode {e}")),
    });
    match (season, episode) {
        (Some(season), Some((short, _))) => Some(format!("S{season} · {short}")),
        (Some(season), None) => Some(format!("Season {season}")),
        (None, Some((_, long))) => Some(long),
        (None, None) => None,
    }
}

/// A tag's confidence, the model whose score it is, then path: "85% · wd-v3 ·
/// /animals" (the web app's `tagDescription`, with the model). The root path ("/")
/// says nothing and is left out.
fn tag_label(confidence: Option<u16>, model: Option<&str>, path: Option<&str>) -> Option<String> {
    let parts: Vec<String> = [
        confidence.map(|c| format!("{c}%")),
        model.filter(|m| !m.is_empty()).map(str::to_owned),
        path.filter(|p| !p.is_empty() && *p != "/")
            .map(str::to_owned),
    ]
    .into_iter()
    .flatten()
    .collect();
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// The web app's `linkString`: a link's host (without `www.`), else its platform.
/// With the account that posted it ([`OriginAccount::new`]).
pub(crate) fn origin(link: &RsLink) -> Origin {
    let account = OriginAccount::new(link);
    let id = link.id.trim();
    if link.platform != "link" || id.is_empty() {
        return Origin {
            label: link.platform.clone(),
            url: None,
            account,
        };
    }
    match url::Url::parse(id) {
        Ok(url) => Origin {
            label: (url.host_str())
                .map(|host| host.trim_start_matches("www.").to_owned())
                .unwrap_or_else(|| id.to_owned()),
            url: matches!(url.scheme(), "http" | "https").then(|| id.to_owned()),
            account,
        },
        Err(_) => Origin {
            label: id.to_owned(),
            url: None,
            account,
        },
    }
}

/// The info rows: only those the media has a value for.
fn info(item: &Media) -> Vec<Detail> {
    let mut rows = Vec::new();
    let mut push = |label: &'static str, value: Option<String>| {
        if let Some(value) = value.filter(|v| !v.trim().is_empty()) {
            rows.push(Detail { label, value });
        }
    };
    let video = is_video(item);
    push("Type", Some(item.mimetype.clone()));
    push("Size", item.size.map(text::bytes));
    push("Dimensions", dimensions(item));
    push(
        "Duration",
        (item.duration)
            .filter(|d| *d > 0 && video)
            .map(|d| text::duration(d as u64)),
    );
    push(
        "Pages",
        item.pages.filter(|p| *p > 0).map(|p| p.to_string()),
    );
    push("Camera", item.model.clone());
    if item.kind == FileType::Photo {
        let shutter = item.sspeed.as_deref();
        push(
            "Exposure",
            text::exposure(item.focal, item.f_number, shutter, item.iso),
        );
    }
    if video {
        push("Video", video_line(item));
    }
    push("Color profile", item.icc.clone());
    push("Uploader", item.uploader.clone());
    rows
}

/// "29.97 fps · H.264, AAC · 12.4 Mb/s": the parts the media has.
fn video_line(item: &Media) -> Option<String> {
    let codecs: Vec<String> = (item.vcodecs.iter().flatten())
        .filter(|c| !c.trim().is_empty())
        .map(|c| text::video_codec(c))
        .chain((item.acodecs.iter().flatten()).filter_map(|c| super::tracks::codec_name(c)))
        .collect();
    let parts: Vec<String> = [
        (item.fps)
            .filter(|f| f.is_finite() && *f > 0.)
            .map(|f| format!("{} fps", text::decimals(f, 2))),
        (!codecs.is_empty()).then(|| codecs.join(", ")),
        item.bitrate.filter(|b| *b > 0).map(text::bitrate),
    ]
    .into_iter()
    .flatten()
    .collect();
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// One choice of the "Add" field.
#[derive(Debug, Clone, PartialEq)]
pub struct AddChoice {
    pub kind: RelationKind,
    pub id: String,
    pub name: String,
    /// A tag's path.
    pub detail: Option<String>,
    /// Already set on the media or the book: shown so it can be seen, not added again.
    pub present: bool,
}

fn choice(kind: RelationKind, id: &str, name: &str, detail: Option<String>) -> AddChoice {
    AddChoice {
        kind,
        id: id.to_owned(),
        name: name.to_owned(),
        detail,
        present: false,
    }
}

/// The items that the words of `typed` find ([`words_rank`]), the best first, then by
/// name, `limit` at most; those `present` says are set marked so.
fn ranked<'a>(
    kind: RelationKind,
    items: impl Iterator<Item = (&'a str, Candidate<'a>)>,
    typed: &str,
    limit: usize,
    present: impl Fn(&str) -> bool,
) -> Vec<AddChoice> {
    let words: Vec<&str> = typed.split_whitespace().collect();
    let found = items
        .filter_map(|(id, candidate)| {
            let rank = words_rank(&words, &candidate)?;
            let detail = (candidate.path)
                .filter(|p| !p.is_empty() && *p != "/")
                .map(str::to_owned);
            let item = AddChoice {
                present: present(id),
                ..choice(kind, id, candidate.name, detail)
            };
            Some(Found::new(&candidate, rank, item))
        })
        .collect();
    best(found, limit)
}

/// What the "Add" field offers for `typed` (the web app's `DetailAutocomplete`): the
/// people, tags, series, movies and books that the words typed find ([`words_rank`]:
/// each in a name or another name, or a tag's path, without case or accents: "cloth
/// sk" finds the tag "skirt" in "/cloth"), `per_kind` of each, in that kind order
/// ([`best`]: the best first, tags then by their full path). What
/// the media has is marked [`AddChoice::present`], generated or not, except its tags
/// a model scored, 100 % included (adding one validates it).
/// Generated tags only with `generated` (the generated tags shown) or set. Nothing typed:
/// nothing.
pub fn add_choices(
    typed: &str,
    names: &Names,
    media: &MediaItem,
    generated: bool,
    per_kind: usize,
) -> Vec<AddChoice> {
    if typed.trim().is_empty() || per_kind == 0 {
        return Vec::new();
    }
    let relations = media.relations.as_ref();
    let people: Vec<&str> = (relations
        .and_then(|r| r.people.as_ref())
        .into_iter()
        .flatten())
    .map(|p| p.id.as_str())
    .collect();
    let tags: Vec<&str> = (relations
        .and_then(|r| r.tags.as_ref())
        .into_iter()
        .flatten())
    .filter(|t| t.model.is_none())
    .map(|t| t.id.as_str())
    .collect();
    let series: Vec<&str> = (relations
        .and_then(|r| r.series.as_ref())
        .into_iter()
        .flatten())
    .map(|s| s.id.as_str())
    .collect();
    let listed = |list: Option<&Vec<String>>| -> Vec<String> { list.cloned().unwrap_or_default() };
    let movies = listed(relations.and_then(|r| r.movies.as_ref()));
    let books = listed(relations.and_then(|r| r.books.as_ref()));

    let mut choices = Vec::new();
    choices.extend(ranked(
        RelationKind::Person,
        (names.people.list.iter())
            .map(|p| (p.id.as_str(), Candidate::new(&p.name, p.alt.as_ref()))),
        typed,
        per_kind,
        |id| people.contains(&id),
    ));
    choices.extend(ranked(
        RelationKind::Tag,
        (names.tags.list.iter())
            // A generated tag the media has shows, set, like any other.
            .filter(|t| generated || !t.generated || tags.contains(&t.id.as_str()))
            .map(|t| {
                let candidate = Candidate {
                    path: Some(&t.path),
                    generated: t.generated,
                    ..Candidate::new(&t.name, t.alt.as_ref())
                };
                (t.id.as_str(), candidate)
            }),
        typed,
        per_kind,
        |id| tags.contains(&id),
    ));
    choices.extend(ranked(
        RelationKind::Serie,
        (names.series.list.iter())
            .map(|s| (s.id.as_str(), Candidate::new(&s.name, s.alt.as_ref()))),
        typed,
        per_kind,
        |id| series.contains(&id),
    ));
    choices.extend(ranked(
        RelationKind::Movie,
        (names.movies.list.iter()).map(|m| (m.id.as_str(), Candidate::new(&m.name, None))),
        typed,
        per_kind,
        |id| movies.iter().any(|m| m == id),
    ));
    choices.extend(ranked(
        RelationKind::Book,
        (names.books.list.iter()).map(|b| (b.id.as_str(), Candidate::new(&b.name, None))),
        typed,
        per_kind,
        |id| books.iter().any(|b| b == id),
    ));
    choices
}

/// A tag picker's placeholder.
pub const TAG_PICKER_PLACEHOLDER: &str = "Search or create a tag";

/// The folders of the AI tags among the library's tags: the root `ai` folders and the
/// folders under them (a model's own folder: one holding other tags). The server takes
/// none of them as a tag to merge into or to move a model's id to.
fn ai_folders(names: &Names) -> HashSet<&str> {
    let tags = &names.tags.list;
    let ai: HashSet<&str> = (tags.iter())
        .filter(|t| t.parent.is_none() && t.name.trim().eq_ignore_ascii_case("ai"))
        .map(|t| t.id.as_str())
        .collect();
    let parents: HashSet<&str> = (tags.iter()).filter_map(|t| t.parent.as_deref()).collect();
    let folders = (tags.iter())
        .filter(|t| {
            t.parent.as_deref().is_some_and(|p| ai.contains(p)) && parents.contains(t.id.as_str())
        })
        .map(|t| t.id.as_str());
    ai.iter().copied().chain(folders).collect()
}

/// What a tag picker offers for `typed` (the tag a tag is merged into, or a model's
/// id moved to): the tags the words typed find, as [`add_choices`] finds them (generated
/// ones too), the best first, `limit` at most, leaving out the tags `skip` names (the
/// tag merged, the one holding the id already) and the folders of the AI tags (the
/// root `ai`, a model's folder under it). Nothing typed: nothing. Offer to create one
/// when [`can_create_tag`] says so.
pub fn tag_choices(typed: &str, names: &Names, skip: &[&str], limit: usize) -> Vec<AddChoice> {
    if typed.trim().is_empty() || limit == 0 {
        return Vec::new();
    }
    let folders = ai_folders(names);
    ranked(
        RelationKind::Tag,
        (names.tags.list.iter())
            .filter(|t| !skip.contains(&t.id.as_str()) && !folders.contains(t.id.as_str()))
            .map(|t| {
                let candidate = Candidate {
                    path: Some(&t.path),
                    generated: t.generated,
                    ..Candidate::new(&t.name, t.alt.as_ref())
                };
                (t.id.as_str(), candidate)
            }),
        typed,
        limit,
        |_| false,
    )
}

/// Whether a tag picker offers to create a tag named `typed`: a tag created is made at
/// the root, so unless a root tag other than those `skip` names has that name (without
/// case or accents, spaces around left out). A tag of that name in a folder (a model's
/// AI tag) does not stop it.
pub fn can_create_tag(typed: &str, names: &Names, skip: &[&str]) -> bool {
    let typed = fold(typed.trim());
    !typed.is_empty()
        && !(names.tags.list.iter()).any(|t| {
            t.parent.is_none() && !skip.contains(&t.id.as_str()) && fold(t.name.trim()) == typed
        })
}

/// An item of a tag chip's menu (a right click on it).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TagMenuItem {
    /// The tag becomes the user's: no longer generated ([`validate_tag`]).
    Validate,
    /// The tag is merged into another one ([`TagMerge`]).
    Merge,
}

impl TagMenuItem {
    pub fn label(self) -> &'static str {
        match self {
            TagMenuItem::Validate => "Validate tag",
            TagMenuItem::Merge => "Merge into a tag…",
        }
    }
}

/// What a tag chip's menu offers: changes of the tag itself, which the server's tag
/// routes allow a library admin only ([`Access::admin`]); nothing for others.
/// "Validate tag" only for a generated tag: the tag becomes the user's, while the
/// chip's check validates the media's score.
pub fn tag_menu(chip: &TagChip, access: Access) -> Vec<TagMenuItem> {
    if !access.admin {
        return Vec::new();
    }
    let validate = chip.generated.then_some(TagMenuItem::Validate);
    validate.into_iter().chain([TagMenuItem::Merge]).collect()
}

/// The change "Validate tag" makes ([`crate::LibraryApi::update_tag`]): the tag is no
/// longer generated, a person's now (removing a model's tags keeps it).
pub fn validate_tag() -> TagForUpdate {
    TagForUpdate {
        generated: Some(false),
        ..Default::default()
    }
}

/// For [`TagMerge::failure`]'s helper after "Validate tag":
/// `model_tags::failure(VALIDATE_TAG_ACTION, error)`.
pub const VALIDATE_TAG_ACTION: &str = "validate the tag";

/// Merging a tag into another ([`crate::LibraryApi::merge_tag`]): asks first, it
/// deletes the tag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TagMerge;

impl TagMerge {
    pub const CONFIRM: &str = "Merge";
    pub const ACTION: &str = "merge the tag";

    /// The picker's title: "Merge “long hair” into…".
    pub fn pick_title(tag: &str) -> String {
        format!("Merge “{tag}” into…")
    }

    pub fn title(tag: &str, into: &str) -> String {
        format!("Merge “{tag}” into “{into}”?")
    }

    pub fn description(tag: &str, into: &str) -> String {
        format!(
            "Its medias, other names and ids go to “{into}”, then “{tag}” is deleted. This can’t be undone."
        )
    }

    pub fn done(tag: &str, into: &str) -> String {
        format!("“{tag}” was merged into “{into}”.")
    }

    /// Why it could not be merged: only a library admin merges tags.
    pub fn failure(error: &crate::Error) -> String {
        super::library_settings::model_tags::failure(Self::ACTION, error)
    }
}

/// Whether `typed` names nothing of `kind` exactly (without case or accents, spaces
/// around left out): the "Add" field offers to create it.
pub fn can_create(typed: &str, names: &Names, kind: RelationKind) -> bool {
    let typed = fold(typed.trim());
    !typed.is_empty() && !(names.names_of(kind).into_iter()).any(|name| fold(name.trim()) == typed)
}

/// The queue action adding a relation to a media. A tag goes without a confidence: it
/// validates one the server's model set. A series is added whole (no season or
/// episode). A movie or a book replaces the media's one.
#[cfg(feature = "mirror")]
pub fn add_action(media: &str, kind: RelationKind, id: &str) -> Action {
    let media = media.to_owned();
    let reference = || MediaItemReference {
        id: id.to_owned(),
        conf: None,
        model: None,
    };
    match kind {
        RelationKind::Person => Action::MediaAddPeople {
            media,
            people: vec![reference()],
        },
        RelationKind::Tag => Action::MediaAddTags {
            media,
            tags: vec![reference()],
        },
        RelationKind::Serie => Action::MediaAddSeries {
            media,
            series: vec![FileEpisode {
                id: id.to_owned(),
                season: None,
                episode: None,
                episode_to: None,
            }],
        },
        RelationKind::Movie => Action::MediaMovie {
            media,
            movie: id.to_owned(),
        },
        RelationKind::Book => Action::MediaBook {
            media,
            book: id.to_owned(),
        },
    }
}

/// The queue action removing a chip's relation from a media (a series entry by its
/// season and episode; a movie or a book needs a server with `removeMovie` and
/// `removeBook`, an older one leaving it).
#[cfg(feature = "mirror")]
pub fn remove_action(media: &str, chip: &Chip) -> Action {
    let media = media.to_owned();
    match chip.kind {
        RelationKind::Person => Action::MediaRemovePeople {
            media,
            people: vec![chip.id.clone()],
        },
        RelationKind::Tag => Action::MediaRemoveTags {
            media,
            tags: vec![chip.id.clone()],
        },
        RelationKind::Serie => Action::MediaRemoveSeries {
            media,
            series: vec![FileEpisode {
                id: chip.id.clone(),
                season: chip.season,
                episode: chip.episode,
                episode_to: None,
            }],
        },
        RelationKind::Movie => Action::MediaRemoveMovie {
            media,
            movie: chip.id.clone(),
        },
        RelationKind::Book => Action::MediaRemoveBook {
            media,
            book: chip.id.clone(),
        },
    }
}

/// The queue action adding tags copied from another media: a person's choices, as
/// the server keeps them (no model, no confidence).
#[cfg(feature = "mirror")]
pub fn paste_tags_action(media: &str, tags: &[MediaItemReference]) -> Action {
    let tags = (tags.iter())
        .map(|tag| MediaItemReference {
            id: tag.id.clone(),
            conf: None,
            model: None,
        })
        .collect();
    Action::MediaAddTags {
        media: media.to_owned(),
        tags,
    }
}

/// What a book's "Add" field offers for `typed`: the people, tags and series that the
/// words typed find, like [`add_choices`], `per_kind` of each. What the book has
/// (its `chips`) is marked [`AddChoice::present`]; a series replaces the book's own.
pub fn book_add_choices(
    typed: &str,
    names: &Names,
    chips: &[Chip],
    per_kind: usize,
) -> Vec<AddChoice> {
    if typed.trim().is_empty() || per_kind == 0 {
        return Vec::new();
    }
    let has = |kind: RelationKind, id: &str| chips.iter().any(|c| c.kind == kind && c.id == id);
    let mut choices = Vec::new();
    choices.extend(ranked(
        RelationKind::Person,
        (names.people.list.iter())
            .map(|p| (p.id.as_str(), Candidate::new(&p.name, p.alt.as_ref()))),
        typed,
        per_kind,
        |id| has(RelationKind::Person, id),
    ));
    choices.extend(ranked(
        RelationKind::Tag,
        // A generated tag the book has (a source's) shows, set, like any other.
        (names.tags.list.iter())
            .filter(|t| !t.generated || has(RelationKind::Tag, &t.id))
            .map(|t| {
                let candidate = Candidate {
                    path: Some(&t.path),
                    generated: t.generated,
                    ..Candidate::new(&t.name, t.alt.as_ref())
                };
                (t.id.as_str(), candidate)
            }),
        typed,
        per_kind,
        |id| has(RelationKind::Tag, id),
    ));
    choices.extend(ranked(
        RelationKind::Serie,
        (names.series.list.iter())
            .map(|s| (s.id.as_str(), Candidate::new(&s.name, s.alt.as_ref()))),
        typed,
        per_kind,
        |id| has(RelationKind::Serie, id),
    ));
    choices
}

/// The queue action adding a person, a tag or a series to a book. A series replaces
/// the book's own, the book keeping its volume. `None` for a movie or a book.
#[cfg(feature = "mirror")]
pub fn book_add_action(book: &str, kind: RelationKind, id: &str) -> Option<Action> {
    let book = book.to_owned();
    let reference = || MediaItemReference {
        id: id.to_owned(),
        conf: None,
        model: None,
    };
    match kind {
        RelationKind::Person => Some(Action::BookAddPeople {
            book,
            people: vec![reference()],
        }),
        RelationKind::Tag => Some(Action::BookAddTags {
            book,
            tags: vec![reference()],
        }),
        RelationKind::Serie => Some(Action::BookSerie {
            book,
            serie: Some(id.to_owned()),
            volume: None,
        }),
        RelationKind::Movie | RelationKind::Book => None,
    }
}

/// The queue action removing a chip of a book: its series takes it out of the series.
/// `None` for a movie or a book.
#[cfg(feature = "mirror")]
pub fn book_remove_action(book: &str, chip: &Chip) -> Option<Action> {
    let book = book.to_owned();
    match chip.kind {
        RelationKind::Person => Some(Action::BookRemovePeople {
            book,
            people: vec![chip.id.clone()],
        }),
        RelationKind::Tag => Some(Action::BookRemoveTags {
            book,
            tags: vec![chip.id.clone()],
        }),
        RelationKind::Serie => Some(Action::BookSerie {
            book,
            serie: None,
            volume: None,
        }),
        RelationKind::Movie | RelationKind::Book => None,
    }
}

/// A place typed by the user: "48.8566, 2.3522" (a comma, spaces, or both between the
/// two) to (lat, long). `None` when it is not two numbers, or not a place on Earth.
pub fn parse_place(text: &str) -> Option<(f64, f64)> {
    let parts: Vec<&str> = (text.split(|c: char| c == ',' || c.is_whitespace()))
        .filter(|p| !p.is_empty())
        .collect();
    let [lat, long] = parts.as_slice() else {
        return None;
    };
    let (lat, long) = (lat.parse::<f64>().ok()?, long.parse::<f64>().ok()?);
    let valid = lat.is_finite() && long.is_finite() && lat.abs() <= 90. && long.abs() <= 180.;
    valid.then_some((lat, long))
}

/// A face found in a media.
#[derive(Debug, Clone, PartialEq)]
pub struct FaceRow {
    pub id: String,
    /// The person it was given to.
    pub person: Option<Chip>,
    /// How sure the detector is: "92%".
    pub confidence: Option<String>,
}

/// A media's faces: given to a person, and not.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Faces {
    pub assigned: Vec<FaceRow>,
    pub unassigned: Vec<FaceRow>,
}

/// A media's faces (`LibraryApi::get_media_faces`) as the panel lists them, in the
/// order given.
pub fn faces(faces: Vec<FaceEmbedding>, names: &Names) -> Faces {
    let mut rows = Faces::default();
    for face in faces {
        let row = FaceRow {
            person: (face.person_id.as_deref())
                .filter(|id| !id.is_empty())
                .map(|id| Chip::new(names, RelationKind::Person, id, None)),
            confidence: (face.confidence)
                .filter(|c| c.is_finite() && *c > 0.)
                .map(|c| format!("{}%", (c * 100.).round() as i64)),
            id: face.id,
        };
        if row.person.is_some() {
            rows.assigned.push(row);
        } else {
            rows.unassigned.push(row);
        }
    }
    rows
}

/// Whether a media plays as a video.
pub fn is_video(media: &Media) -> bool {
    media.kind == FileType::Video || media.mimetype.starts_with("video/")
}

/// Whether a media has relations, whose names need reading.
pub fn has_relations(media: &MediaItem) -> bool {
    media.relations.as_ref().is_some_and(|r| {
        r.people.as_ref().is_some_and(|p| !p.is_empty())
            || r.tags.as_ref().is_some_and(|t| !t.is_empty())
            || r.series.as_ref().is_some_and(|s| !s.is_empty())
            || r.movies.as_ref().is_some_and(|m| !m.is_empty())
            || r.books.as_ref().is_some_and(|b| !b.is_empty())
    })
}

/// An OpenStreetMap page centred on the media's place.
pub fn map_url(media: &Media) -> Option<String> {
    let (lat, long) = (media.lat?, media.long?);
    Some(format!(
        "https://www.openstreetmap.org/?mlat={lat:.6}&mlon={long:.6}#map=15/{lat:.6}/{long:.6}"
    ))
}

/// The size a photo shows at before its file is read: the media's, its sides swapped
/// when its EXIF orientation turns it a quarter (5 to 8).
pub fn shown_size(media: &Media) -> (u64, u64) {
    let (w, h) = (
        media.width.unwrap_or(0) as u64,
        media.height.unwrap_or(0) as u64,
    );
    if media.orientation.is_some_and(|o| (5..=8).contains(&o)) {
        (h, w)
    } else {
        (w, h)
    }
}

fn dimensions(media: &Media) -> Option<String> {
    let (width, height) = (media.width?, media.height?);
    let megapixels = (width * height) as f64 / 1_000_000.;
    Some(if media.kind == FileType::Photo && megapixels >= 1. {
        format!("{width} × {height} ({megapixels:.0} MP)")
    } else {
        format!("{width} × {height}")
    })
}

#[cfg(test)]
mod tests;
