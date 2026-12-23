//! What a library's grid shows: its order ([`Sorting`]) and its filters
//! ([`MediaFilter`]), as a user sets them, turned into a [`MediaQuery`] by
//! [`MediaFilter::query`], and the wording of their tokens ([`MediaFilter::tokens`]).
//! A search field offers people, tags and series as the user types ([`suggestions`]:
//! each word typed in a name, another name or a tag's folders, without case or
//! accents; the details' Add field searches the same way).
//!
//! An app keeps these values and draws their controls; it never builds a query itself.
//! Ranges here are inclusive and in the user's units (megabytes, minutes, local days,
//! the rating scale). The server and the copy compare dates and durations strictly
//! (`<`, `>`), sizes and ratings inclusively (`<=`, `>=`), in bytes, seconds and
//! milliseconds: `query` gives each bound what they need, so a filter matches the same
//! medias in every app, offline or not.
//!
//! Days are the user's: the app gives where a local day starts in its time zone
//! (`day_start`), since a day's start depends on the zone and its daylight saving.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use time::{Date, Month};

use crate::types::media::{FileType, Media, MediaQuery, RsSort, SqlOrder};
use crate::types::person::Person;
use crate::types::serie::Serie;
use crate::types::tag::Tag;

/// What the grid is sorted by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SortKey {
    /// When the photo or video was taken (`created`).
    #[default]
    Taken,
    /// When it was added to the library.
    Added,
    Name,
    Rating,
    Size,
    /// How long a video or a sound lasts; a media without a duration counts as the
    /// shortest.
    Duration,
}

impl SortKey {
    pub const ALL: [SortKey; 6] = [
        SortKey::Taken,
        SortKey::Added,
        SortKey::Name,
        SortKey::Rating,
        SortKey::Size,
        SortKey::Duration,
    ];

    pub fn label(self) -> &'static str {
        match self {
            SortKey::Taken => "Date Taken",
            SortKey::Added => "Date Added",
            SortKey::Name => "Name",
            SortKey::Rating => "Rating",
            SortKey::Size => "Size",
            SortKey::Duration => "Duration",
        }
    }

    /// The direction a key starts in when chosen: newest, highest, largest and longest
    /// first, names from A.
    pub fn natural_descending(self) -> bool {
        self != SortKey::Name
    }

    /// The two directions, as the key reads them: `(descending, ascending)`.
    pub fn direction_labels(self) -> (&'static str, &'static str) {
        match self {
            SortKey::Taken | SortKey::Added => ("Newest First", "Oldest First"),
            SortKey::Name => ("Z to A", "A to Z"),
            SortKey::Rating => ("Highest First", "Lowest First"),
            SortKey::Size => ("Largest First", "Smallest First"),
            SortKey::Duration => ("Longest First", "Shortest First"),
        }
    }

    /// Whether a media changed from `old` to `new` keeps its place in this order: the
    /// values the order reads are the same (the rating's tie-break, `added`, too; the
    /// id, the last tie-break, never changes). A grid can then put it in its cell
    /// without reading its medias again.
    ///
    /// Never by name in an encrypted library (`crypt`): the copy orders its stored
    /// names, encrypted, and the medias come with them decrypted. The same name can be
    /// stored otherwise (written in clear by a rename, then encrypted by the server with
    /// a new IV) and move.
    pub fn keeps_place(self, old: &Media, new: &Media, crypt: bool) -> bool {
        match self {
            SortKey::Taken => old.created == new.created,
            SortKey::Added => old.added == new.added,
            SortKey::Name => !crypt && old.name == new.name,
            SortKey::Rating => old.rating == new.rating && old.added == new.added,
            SortKey::Size => old.size == new.size,
            SortKey::Duration => old.duration == new.duration,
        }
    }

    /// The query's sort.
    pub fn rs_sort(self) -> RsSort {
        match self {
            SortKey::Taken => RsSort::Created,
            SortKey::Added => RsSort::Added,
            SortKey::Name => RsSort::Name,
            SortKey::Rating => RsSort::Rating,
            SortKey::Size => RsSort::Size,
            SortKey::Duration => RsSort::Duration,
        }
    }
}

/// The grid's order: newest taken first by default, like
/// [`grid_query`](crate::app::grid_query). Serialized in camelCase, for an app to keep.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Sorting {
    pub key: SortKey,
    pub descending: bool,
}

impl Default for Sorting {
    fn default() -> Self {
        Sorting {
            key: SortKey::Taken,
            descending: true,
        }
    }
}

impl Sorting {
    /// Sorted by `key`, in its natural direction.
    pub fn by(key: SortKey) -> Self {
        Sorting {
            key,
            descending: key.natural_descending(),
        }
    }

    /// The direction, as the key reads it ("Newest First").
    pub fn direction_label(self) -> &'static str {
        let (descending, ascending) = self.key.direction_labels();
        if self.descending {
            descending
        } else {
            ascending
        }
    }
}

/// Which kind of media shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum KindFilter {
    #[default]
    All,
    Photos,
    Videos,
    /// Neither photos nor videos: books, archives, other files.
    Other,
}

impl KindFilter {
    pub const ALL: [KindFilter; 4] = [
        KindFilter::All,
        KindFilter::Photos,
        KindFilter::Videos,
        KindFilter::Other,
    ];

    pub fn label(self) -> &'static str {
        match self {
            KindFilter::All => "All",
            KindFilter::Photos => "Photos",
            KindFilter::Videos => "Videos",
            KindFilter::Other => "Other",
        }
    }

    /// The query's types: none for all.
    pub fn types(self) -> Vec<FileType> {
        match self {
            KindFilter::All => Vec::new(),
            KindFilter::Photos => vec![FileType::Photo],
            KindFilter::Videos => vec![FileType::Video],
            KindFilter::Other => vec![
                FileType::Other,
                FileType::Archive,
                FileType::Album,
                FileType::Book,
                FileType::Directory,
            ],
        }
    }
}

/// A person, tag or series a media must be linked to.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Relation {
    Person(String),
    Tag(String),
    Serie(String),
}

impl Relation {
    /// The group a search field shows it under: "People", "Tags", "Series".
    pub fn group(&self) -> &'static str {
        match self {
            Relation::Person(_) => "People",
            Relation::Tag(_) => "Tags",
            Relation::Serie(_) => "Series",
        }
    }
}

/// A relation with its name, as its token reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamedRelation {
    pub relation: Relation,
    pub name: String,
}

/// A tag with its name, as its token reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct NamedTag {
    pub id: String,
    pub name: String,
}

/// Text as searches compare it: lower case, Latin letters without their accents
/// ("Élodie" reads "elodie"), so typing without accents finds names with them. An
/// accent written apart from its letter (decomposed Unicode, as macOS file names
/// have it) is a combining mark: dropped too.
pub fn fold(text: &str) -> String {
    text.chars()
        .filter(|c| !('\u{300}'..='\u{36f}').contains(c))
        .flat_map(char::to_lowercase)
        .map(|c| match c {
            'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' => 'a',
            'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => 'c',
            'ď' | 'đ' => 'd',
            'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' => 'e',
            'ĝ' | 'ğ' | 'ġ' | 'ģ' => 'g',
            'ì' | 'í' | 'î' | 'ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' | 'ı' => 'i',
            'ł' | 'ľ' | 'ĺ' | 'ļ' => 'l',
            'ñ' | 'ń' | 'ņ' | 'ň' => 'n',
            'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ŏ' | 'ő' => 'o',
            'ŕ' | 'ř' => 'r',
            'ś' | 'ŝ' | 'ş' | 'š' => 's',
            'ţ' | 'ť' => 't',
            'ù' | 'ú' | 'û' | 'ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' => 'u',
            'ý' | 'ÿ' => 'y',
            'ź' | 'ż' | 'ž' => 'z',
            c => c,
        })
        .collect()
}

/// Whether a title is found by `text` (folded: [`fold`]): in one of its `names`, the
/// name it has in the library, its original one, its others. The same for movies, shows
/// and books; every one is found by nothing typed.
#[cfg(feature = "mirror")]
pub(super) fn found_by<'a>(text: &str, names: impl IntoIterator<Item = &'a str>) -> bool {
    text.is_empty() || (names.into_iter()).any(|name| fold(name).contains(text))
}

impl NamedRelation {
    fn is_tag(&self, id: &str) -> bool {
        matches!(&self.relation, Relation::Tag(tag) if tag == id)
    }
}

/// How well a name matches what was typed, folded both ([`fold`]): 0 when the name
/// starts with it, 1 when a word of it does, 2 when it is anywhere else; `None` when
/// it is not in the name or nothing was typed.
pub fn match_rank(name: &str, typed: &str) -> Option<u8> {
    let typed = fold(typed.trim());
    if typed.is_empty() {
        return None;
    }
    let name = fold(name);
    (name.match_indices(&typed))
        .map(|(at, _)| match name[..at].chars().next_back() {
            None => 0,
            Some(before) if !before.is_alphanumeric() => 1,
            Some(_) => 2,
        })
        .min()
}

/// An item a search field may offer ([`suggestions`]), with its other names and, for a
/// tag, its path: the words typed are looked for in them too.
#[derive(Debug, Clone, PartialEq)]
pub struct Suggestible {
    pub named: NamedRelation,
    pub alt: Vec<String>,
    /// A tag's folders: "/cloth".
    pub path: Option<String>,
    /// A tag a model made, untouched by a person: shown after the others.
    pub generated: bool,
}

impl From<NamedRelation> for Suggestible {
    fn from(named: NamedRelation) -> Self {
        Suggestible {
            named,
            alt: Vec::new(),
            path: None,
            generated: false,
        }
    }
}

/// What a search field offers for what was typed: the people, tags and series among
/// `choices` that the words typed find ([`words_rank`]: "cloth sk" finds the tag
/// "skirt" in "/cloth"), `per_kind` of each at most ([`best`]), people first, then
/// tags, then series. The ones already `picked` are left out.
pub fn suggestions(
    typed: &str,
    choices: &[Suggestible],
    picked: &[NamedRelation],
    per_kind: usize,
) -> Vec<NamedRelation> {
    let words: Vec<&str> = typed.split_whitespace().collect();
    if words.is_empty() {
        return Vec::new();
    }
    let kind = |relation: &Relation| match relation {
        Relation::Person(_) => 0,
        Relation::Tag(_) => 1,
        Relation::Serie(_) => 2,
    };
    let mut shown = Vec::new();
    for wanted in 0..3 {
        let found = (choices.iter())
            .filter(|choice| kind(&choice.named.relation) == wanted)
            .filter(|choice| !picked.iter().any(|p| p.relation == choice.named.relation))
            .filter_map(|choice| {
                let candidate = Candidate {
                    name: &choice.named.name,
                    alt: &choice.alt,
                    path: choice.path.as_deref(),
                    generated: choice.generated,
                };
                let rank = words_rank(&words, &candidate)?;
                Some(Found::new(&candidate, rank, choice.named.clone()))
            })
            .collect();
        shown.extend(best(found, per_kind));
    }
    shown
}

/// The people, tags and series of a library, as a grid's filters offer them: the
/// inspector's lists, the search field's suggestions (by name, other names and a tag's
/// folders) and the names of the tokens. [`Self::read`] reads them from the copy, once
/// at the grid's opening and again when they change.
#[derive(Debug, Clone, Default)]
pub struct LibraryRelations {
    people: Vec<Person>,
    tags: Vec<Tag>,
    series: Vec<Serie>,
    choices: Vec<Suggestible>,
    names: HashMap<Relation, String>,
}

impl LibraryRelations {
    pub fn new(people: Vec<Person>, tags: Vec<Tag>, series: Vec<Serie>) -> Self {
        let choice = |relation: Relation, name: &str, alt: Option<&Vec<String>>| Suggestible {
            named: NamedRelation {
                relation,
                name: name.to_owned(),
            },
            alt: alt.cloned().unwrap_or_default(),
            path: None,
            generated: false,
        };
        let choices: Vec<Suggestible> = (people.iter())
            .map(|p| choice(Relation::Person(p.id.clone()), &p.name, p.alt.as_ref()))
            .chain(tags.iter().map(|t| Suggestible {
                path: Some(t.path.clone()),
                generated: t.generated,
                ..choice(Relation::Tag(t.id.clone()), &t.name, t.alt.as_ref())
            }))
            .chain(
                (series.iter())
                    .map(|s| choice(Relation::Serie(s.id.clone()), &s.name, s.alt.as_ref())),
            )
            .collect();
        let names = (choices.iter())
            .map(|c| (c.named.relation.clone(), c.named.name.clone()))
            .collect();
        LibraryRelations {
            people,
            tags,
            series,
            choices,
            names,
        }
    }

    /// The library's people, tags and series, from its copy (offline too).
    #[cfg(feature = "mirror")]
    pub async fn read(copy: &super::ServerCopy, library: &str) -> crate::error::Result<Self> {
        let people = copy.people(library).await?;
        let tags = copy.tags(library).await?;
        let series = copy.series(library).await?;
        Ok(Self::new(
            people,
            tags,
            series.into_iter().map(|s| s.item).collect(),
        ))
    }

    pub fn people(&self) -> &[Person] {
        &self.people
    }

    pub fn tags(&self) -> &[Tag] {
        &self.tags
    }

    pub fn series(&self) -> &[Serie] {
        &self.series
    }

    /// None at all: the library has no people, tags or series.
    pub fn is_empty(&self) -> bool {
        self.choices.is_empty()
    }

    /// What a search field offers for what was typed ([`suggestions`]).
    pub fn suggestions(
        &self,
        typed: &str,
        picked: &[NamedRelation],
        per_kind: usize,
    ) -> Vec<NamedRelation> {
        suggestions(typed, &self.choices, picked, per_kind)
    }

    /// A relation's current name.
    pub fn name(&self, relation: &Relation) -> Option<&str> {
        self.names.get(relation).map(String::as_str)
    }

    /// Gives the filter's relations and tags left out their current names: a token reads a renamed
    /// person's, tag's or series' new name (the query, by id, stays the same). Whether
    /// a name changed.
    pub fn rename(&self, filter: &mut MediaFilter) -> bool {
        let mut changed = false;
        for named in &mut filter.relations {
            if let Some(name) = self.names.get(&named.relation)
                && *name != named.name
            {
                named.name.clone_from(name);
                changed = true;
            }
        }
        for tag in &mut filter.excluded_tags {
            if let Some(name) = self.names.get(&Relation::Tag(tag.id.clone()))
                && *name != tag.name
            {
                tag.name.clone_from(name);
                changed = true;
            }
        }
        changed
    }
}

/// An item searched: its name, its other names and, for a tag, its path and whether a
/// model made it, untouched by a person (shown after the others, [`best`]).
pub(crate) struct Candidate<'a> {
    pub(crate) name: &'a str,
    pub(crate) alt: &'a [String],
    pub(crate) path: Option<&'a str>,
    pub(crate) generated: bool,
}

impl<'a> Candidate<'a> {
    pub(crate) fn new(name: &'a str, alt: Option<&'a Vec<String>>) -> Self {
        Candidate {
            name,
            alt: alt.map_or(&[], Vec::as_slice),
            path: None,
            generated: false,
        }
    }
}

/// How well the words typed find an item, the lower the better (the web app's
/// search): each word must be in its name or another name ([`match_rank`]: at the
/// start, at a word's start, inside), else in its path (a tag's folders: worse); its
/// worst word gives the rank. `None` when a word is in none.
pub(crate) fn words_rank(words: &[&str], candidate: &Candidate) -> Option<u8> {
    let path = candidate.path.map(fold);
    let mut worst = 0;
    for word in words {
        let in_names = (std::iter::once(candidate.name)
            .chain(candidate.alt.iter().map(String::as_str)))
        .filter_map(|name| match_rank(name, word))
        .min();
        let rank = match in_names {
            Some(rank) => rank,
            None if path.as_ref().is_some_and(|p| p.contains(&fold(word))) => 3,
            None => return None,
        };
        worst = worst.max(rank);
    }
    Some(worst)
}

/// An item found ([`best`]): a generated tag, how well, its name, a tag's full path.
pub(crate) struct Found<T> {
    generated: bool,
    rank: u8,
    name: String,
    full_path: Option<String>,
    item: T,
}

impl<T> Found<T> {
    pub(crate) fn new(candidate: &Candidate, rank: u8, item: T) -> Self {
        Found {
            generated: candidate.generated,
            rank,
            name: fold(candidate.name),
            // The web app's order of tags: their folders, then their name.
            full_path: (candidate.path).map(|path| {
                fold(&format!(
                    "{}/{}",
                    path.trim_end_matches('/'),
                    candidate.name
                ))
            }),
            item,
        }
    }
}

/// The `limit` best of the items of one kind found: the tags a person made or kept
/// first, the generated ones (a model's, untouched) after them; within each, the best
/// match first, then by name. Tags are then shown by their full path within each, so
/// the tags of a folder stay together (the web app's order); the others stay best
/// first.
pub(crate) fn best<T>(mut found: Vec<Found<T>>, limit: usize) -> Vec<T> {
    found.sort_by(|a, b| (a.generated, a.rank, &a.name).cmp(&(b.generated, b.rank, &b.name)));
    found.truncate(limit);
    // Only tags have one: the others keep their order.
    found.sort_by(|a, b| (a.generated, &a.full_path).cmp(&(b.generated, &b.full_path)));
    found.into_iter().map(|found| found.item).collect()
}

/// Local days, both included; either end may be open.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DayRange {
    pub from: Option<Date>,
    pub to: Option<Date>,
}

impl DayRange {
    pub fn is_set(&self) -> bool {
        self.from.is_some() || self.to.is_some()
    }

    /// The query's strict bounds in ms, `(after, before)`: from the first ms of `from`
    /// to the first ms after `to`.
    fn bounds(&self, day_start: &impl Fn(Date) -> Option<i64>) -> (Option<i64>, Option<i64>) {
        let after = self.from.and_then(day_start).map(|ms| ms - 1);
        let before = (self.to).and_then(Date::next_day).and_then(day_start);
        (after, before)
    }

    /// "12 Mar 2024 – 3 Apr 2024", "From 12 Mar 2024", "Until 3 Apr 2024".
    pub fn describe(&self) -> String {
        match (self.from, self.to) {
            (Some(from), Some(to)) if from == to => day_label(from),
            (Some(from), Some(to)) => format!("{} – {}", day_label(from), day_label(to)),
            (Some(from), None) => format!("From {}", day_label(from)),
            (None, Some(to)) => format!("Until {}", day_label(to)),
            (None, None) => String::new(),
        }
    }
}

/// "12 Mar 2024".
pub fn day_label(day: Date) -> String {
    format!("{} {} {}", day.day(), month_label(day.month()), day.year())
}

pub(super) fn month_label(month: Month) -> &'static str {
    match month {
        Month::January => "Jan",
        Month::February => "Feb",
        Month::March => "Mar",
        Month::April => "Apr",
        Month::May => "May",
        Month::June => "Jun",
        Month::July => "Jul",
        Month::August => "Aug",
        Month::September => "Sep",
        Month::October => "Oct",
        Month::November => "Nov",
        Month::December => "Dec",
    }
}

/// Where a day starts in UTC, in ms: `day_start` for an app that shows UTC days.
pub fn utc_day_start(day: Date) -> Option<i64> {
    let seconds = day.midnight().assume_utc().unix_timestamp();
    seconds.checked_mul(1000)
}

/// Where a day starts in the system's time zone, in ms: `day_start` for an app that
/// shows the user's days. A midnight in a daylight saving gap (clocks going from 00:00
/// to 01:00) moves past it, to the day's first valid time.
#[cfg(feature = "local-time")]
pub fn local_day_start(day: Date) -> Option<i64> {
    day_start_in(day, jiff::tz::TimeZone::system())
}

/// How far east of UTC the system's time zone is at `at` (Unix ms), in seconds: where
/// the user's day is, for [`text::when`](super::text::when) and a combined catalog's
/// `with_utc_offset`. 0 for a time out of range.
#[cfg(feature = "local-time")]
pub fn local_utc_offset(at: i64) -> i32 {
    match jiff::Timestamp::from_millisecond(at) {
        Ok(at) => jiff::tz::TimeZone::system().to_offset(at).seconds(),
        Err(_) => 0,
    }
}

#[cfg(feature = "local-time")]
pub(super) fn day_start_in(day: Date, zone: jiff::tz::TimeZone) -> Option<i64> {
    let date = jiff::civil::Date::new(
        i16::try_from(day.year()).ok()?,
        i8::try_from(u8::from(day.month())).ok()?,
        i8::try_from(day.day()).ok()?,
    )
    .ok()?;
    // Midnight, a gap resolved forward ("compatible").
    let start = date.to_zoned_datetime(zone).ok()?;
    Some(start.timestamp().as_millisecond())
}

/// Bounds of a number, both included; either may be open.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Bounds {
    pub min: Option<u64>,
    pub max: Option<u64>,
}

impl Bounds {
    pub fn is_set(&self) -> bool {
        self.min.is_some() || self.max.is_some()
    }

    /// "1–5 MB", "≥ 1 MB", "≤ 5 MB".
    pub fn describe(&self, unit: &str) -> String {
        match (self.min, self.max) {
            (Some(min), Some(max)) => format!("{min}–{max} {unit}"),
            (Some(min), None) => format!("≥ {min} {unit}"),
            (None, Some(max)) => format!("≤ {max} {unit}"),
            (None, None) => String::new(),
        }
    }
}

/// The rating scale of medias.
pub const MAX_RATING: u8 = 10;
/// The minimum tag confidence when a tag is picked and none is set, in percent. The
/// server and the copy apply none without one: `query` always gives it, so a control
/// can start at it.
pub const DEFAULT_TAG_CONFIDENCE: u16 = 50;

const MB: u64 = 1024 * 1024;

/// What narrows the grid. The default shows every media.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MediaFilter {
    pub kind: KindFilter,
    /// Searched in names and descriptions.
    pub text: String,
    /// Each must match (tags include their child tags).
    /// [`Self::ask`] adds one.
    pub relations: Vec<NamedRelation>,
    /// Tags left out: no media that one of them would find in [`Self::relations`]. A tag
    /// is asked or left out, never both: [`Self::leave_out`] and [`Self::ask`] keep the
    /// last choice, and one in both lists is asked.
    pub excluded_tags: Vec<NamedTag>,
    /// Minimum confidence of the tags matched or left out, in percent; `None` for
    /// [`DEFAULT_TAG_CONFIDENCE`].
    /// Applies only with a tag.
    pub tag_confidence: Option<u16>,
    /// Ratings `min..=max` out of [`MAX_RATING`]; `None` for any, unrated included.
    pub rating: Option<(u8, u8)>,
    /// When taken (`created`).
    pub taken: DayRange,
    pub added: DayRange,
    /// In megabytes.
    pub size_mb: Bounds,
    /// In minutes.
    pub duration_min: Bounds,
    /// A video codec, whole and in any case ("h264"): one of those the library has
    /// (`ServerCopy::video_codecs`). The copy finds its other spellings too ("avc1"); the
    /// server, asked the same query, only this one. Blank for any.
    pub video_codec: String,
}

/// One filter that is set, as its removable token says it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Token {
    Kind,
    Text,
    Relation(Relation),
    /// A tag left out, by its id.
    ExcludedTag(String),
    TagConfidence,
    Rating,
    Taken,
    Added,
    Size,
    Duration,
    VideoCodec,
}

impl MediaFilter {
    /// Whether it shows every media: no token.
    pub fn is_empty(&self) -> bool {
        self.tokens().is_empty()
    }

    /// Asks for a person, tag or series; a tag left out until now no longer is.
    pub fn ask(&mut self, named: NamedRelation) {
        if let Relation::Tag(id) = &named.relation {
            self.excluded_tags.retain(|tag| &tag.id != id);
        }
        if !(self.relations.iter()).any(|r| r.relation == named.relation) {
            self.relations.push(named);
        }
    }

    /// Leaves out the medias of a tag, no longer asked if it was.
    pub fn leave_out(&mut self, tag: NamedTag) {
        self.relations.retain(|r| !r.is_tag(&tag.id));
        if !self.excluded_tags.iter().any(|t| t.id == tag.id) {
            self.excluded_tags.push(tag);
        }
    }

    /// The tags left out, but for those asked too.
    fn left_out(&self) -> impl Iterator<Item = &NamedTag> {
        (self.excluded_tags.iter()).filter(|tag| !self.relations.iter().any(|r| r.is_tag(&tag.id)))
    }

    fn has_tags(&self) -> bool {
        !self.excluded_tags.is_empty()
            || (self.relations.iter()).any(|r| matches!(r.relation, Relation::Tag(_)))
    }

    /// The filters set, each with what its token reads, in the order tokens show.
    pub fn tokens(&self) -> Vec<(Token, String)> {
        let mut tokens = Vec::new();
        if self.kind != KindFilter::All {
            tokens.push((Token::Kind, self.kind.label().to_owned()));
        }
        let text = self.text.trim();
        if !text.is_empty() {
            tokens.push((Token::Text, format!("“{text}”")));
        }
        for named in &self.relations {
            tokens.push((Token::Relation(named.relation.clone()), named.name.clone()));
        }
        for tag in self.left_out() {
            tokens.push((
                Token::ExcludedTag(tag.id.clone()),
                format!("Not {}", tag.name),
            ));
        }
        if let Some(confidence) = self.tag_confidence.filter(|_| self.has_tags()) {
            tokens.push((
                Token::TagConfidence,
                format!("Tag confidence ≥ {confidence}%"),
            ));
        }
        if let Some((min, max)) = self.rating {
            let text = match (min, max) {
                (min, MAX_RATING) => format!("Rating ≥ {min}"),
                (0, max) => format!("Rating ≤ {max}"),
                (min, max) if min == max => format!("Rating {min}"),
                (min, max) => format!("Rating {min}–{max}"),
            };
            tokens.push((Token::Rating, text));
        }
        if self.taken.is_set() {
            tokens.push((Token::Taken, format!("Taken: {}", self.taken.describe())));
        }
        if self.added.is_set() {
            tokens.push((Token::Added, format!("Added: {}", self.added.describe())));
        }
        if self.size_mb.is_set() {
            tokens.push((Token::Size, format!("Size {}", self.size_mb.describe("MB"))));
        }
        if self.duration_min.is_set() {
            tokens.push((
                Token::Duration,
                format!("Duration {}", self.duration_min.describe("min")),
            ));
        }
        if !self.video_codec.trim().is_empty() {
            let codec = super::text::video_codec(&self.video_codec);
            tokens.push((Token::VideoCodec, format!("Video codec {codec}")));
        }
        tokens
    }

    /// Removes the filter a token shows.
    pub fn remove(&mut self, token: &Token) {
        match token {
            Token::Kind => self.kind = KindFilter::All,
            Token::Text => self.text.clear(),
            Token::Relation(relation) => self.relations.retain(|r| &r.relation != relation),
            Token::ExcludedTag(id) => self.excluded_tags.retain(|tag| &tag.id != id),
            Token::TagConfidence => self.tag_confidence = None,
            Token::Rating => self.rating = None,
            Token::Taken => self.taken = DayRange::default(),
            Token::Added => self.added = DayRange::default(),
            Token::Size => self.size_mb = Bounds::default(),
            Token::Duration => self.duration_min = Bounds::default(),
            Token::VideoCodec => self.video_codec.clear(),
        }
    }

    /// The query of this filter in this order, for the copy
    /// ([`ServerCopy::medias`](crate::app::ServerCopy::medias)) or the server.
    /// `day_start` gives the first ms of a local day in the app's time zone
    /// ([`utc_day_start`] for UTC); a day it cannot place sets no bound.
    pub fn query(&self, sorting: Sorting, day_start: impl Fn(Date) -> Option<i64>) -> MediaQuery {
        let mut query = MediaQuery {
            sort: sorting.key.rs_sort(),
            order: if sorting.descending {
                SqlOrder::DESC
            } else {
                SqlOrder::ASC
            },
            types: self.kind.types(),
            ..Default::default()
        };
        let text = self.text.trim();
        if !text.is_empty() {
            query.text = Some(text.to_owned());
        }
        for named in &self.relations {
            match &named.relation {
                Relation::Person(id) => query.people.push(id.clone()),
                Relation::Tag(id) => query.tags.push(id.clone()),
                Relation::Serie(id) => query.series.push(id.clone()),
            }
        }
        query.excluded_tags = self.left_out().map(|tag| tag.id.clone()).collect();
        if self.has_tags() {
            query.tags_confidence = Some(self.tag_confidence.unwrap_or(DEFAULT_TAG_CONFIDENCE));
        }
        // Ratings are compared inclusively.
        if let Some((min, max)) = self.rating {
            query.min_rating = Some(min.into());
            // The top of the scale sets no maximum: nothing is above it.
            query.max_rating = (max < MAX_RATING).then_some(max.into());
        }
        // Dates are compared strictly, in ms.
        (query.created_after, query.created_before) = self.taken.bounds(&day_start);
        (query.added_after, query.added_before) = self.added.bounds(&day_start);
        // Sizes are compared inclusively, in bytes: up to the last byte of the maximum.
        query.min_size = self.size_mb.min.map(|mb| mb.saturating_mul(MB));
        query.max_size =
            (self.size_mb.max).map(|mb| mb.saturating_add(1).saturating_mul(MB).saturating_sub(1));
        // Durations are compared strictly, in seconds.
        query.min_duration = (self.duration_min.min)
            .filter(|min| *min > 0)
            .map(|min| min.saturating_mul(60).saturating_sub(1));
        query.max_duration = (self.duration_min.max).map(|max| max.saturating_mul(60) + 1);
        let codec = self.video_codec.trim();
        query.vcodec = (!codec.is_empty()).then(|| codec.to_owned());
        query
    }
}

#[cfg(test)]
mod tests {
    use time::{Date, Month};

    use super::{
        Bounds, DEFAULT_TAG_CONFIDENCE, DayRange, KindFilter, MAX_RATING, MediaFilter,
        NamedRelation, NamedTag, Relation, SortKey, Sorting, Suggestible, Token, fold, match_rank,
        suggestions, utc_day_start,
    };
    use crate::types::media::{FileType, RsSort, SqlOrder};

    /// A change the order does not read keeps a media's place; one it reads moves it.
    #[test]
    fn a_media_keeps_its_place_when_its_order_s_values_stay() {
        use crate::types::media::Media;
        let old = Media {
            id: "m".into(),
            name: "beach.jpg".into(),
            created: Some(1),
            added: Some(2),
            rating: Some(3.0),
            size: Some(4),
            duration: Some(5),
            ..Default::default()
        };
        // Watched further, described, tagged: no order reads it.
        let watched = Media {
            progress: Some(90_000),
            description: Some("Sunny".into()),
            ..old.clone()
        };
        for key in SortKey::ALL {
            assert!(key.keeps_place(&old, &watched, false), "{key:?}");
        }
        // An encrypted library's names are ordered as stored: the same name decrypted
        // may be stored otherwise.
        for key in SortKey::ALL {
            let kept = key.keeps_place(&old, &watched, true);
            assert_eq!(kept, key != SortKey::Name, "{key:?}");
        }
        let moved = [
            (
                SortKey::Taken,
                Media {
                    created: Some(9),
                    ..old.clone()
                },
            ),
            (
                SortKey::Added,
                Media {
                    added: Some(9),
                    ..old.clone()
                },
            ),
            (
                SortKey::Name,
                Media {
                    name: "Beach.jpg".into(),
                    ..old.clone()
                },
            ),
            (
                SortKey::Rating,
                Media {
                    rating: Some(4.0),
                    ..old.clone()
                },
            ),
            // The rating's tie-break.
            (
                SortKey::Rating,
                Media {
                    added: Some(9),
                    ..old.clone()
                },
            ),
            (
                SortKey::Size,
                Media {
                    size: Some(9),
                    ..old.clone()
                },
            ),
            (
                SortKey::Duration,
                Media {
                    duration: None,
                    ..old.clone()
                },
            ),
        ];
        for (key, new) in moved {
            assert!(!key.keeps_place(&old, &new, false), "{key:?}");
        }
        // Another order does not care.
        let taken_later = Media {
            created: Some(9),
            ..old.clone()
        };
        assert!(SortKey::Added.keeps_place(&old, &taken_later, false));
    }

    fn named(relation: Relation, name: &str) -> NamedRelation {
        NamedRelation {
            relation,
            name: name.to_owned(),
        }
    }

    #[test]
    fn library_relations_suggest_and_rename() {
        let person = crate::types::person::Person {
            id: "p1".into(),
            name: "Élodie Martin".into(),
            alt: Some(vec!["Lodie".into()]),
            ..Default::default()
        };
        let tag = crate::types::tag::Tag {
            id: "t1".into(),
            name: "skirt".into(),
            parent: None,
            kind: None,
            alt: None,
            thumb: None,
            params: None,
            modified: 0,
            added: 0,
            generated: false,
            path: "/cloth".into(),
            otherids: None,
        };
        let serie = crate::types::serie::Serie {
            id: "s1".into(),
            name: "Lodge Stories".into(),
            ..Default::default()
        };
        let relations = super::LibraryRelations::new(vec![person], vec![tag], vec![serie]);
        let found = |typed: &str| -> Vec<String> {
            (relations.suggestions(typed, &[], 5).into_iter())
                .map(|n| n.name)
                .collect()
        };
        // Another name, then a series; a tag by its folder.
        assert_eq!(found("lod"), ["Élodie Martin", "Lodge Stories"]);
        assert_eq!(found("cloth sk"), ["skirt"]);
        assert_eq!(Relation::Tag("t1".into()).group(), "Tags");
        assert_eq!(
            relations.name(&Relation::Serie("s1".into())),
            Some("Lodge Stories")
        );
        // A token reads the current name.
        let mut filter = MediaFilter {
            relations: vec![named(Relation::Person("p1".into()), "Elodie")],
            excluded_tags: vec![NamedTag {
                id: "t1".into(),
                name: "dress".into(),
            }],
            ..Default::default()
        };
        assert!(relations.rename(&mut filter));
        assert_eq!(filter.excluded_tags[0].name, "skirt");
        assert_eq!(filter.relations[0].name, "Élodie Martin");
        assert!(!relations.rename(&mut filter));
    }

    #[cfg(feature = "local-time")]
    #[test]
    fn the_local_offset_is_the_system_time_zones() {
        let now = 1_800_000_000_000;
        let expected = (jiff::tz::TimeZone::system())
            .to_offset(jiff::Timestamp::from_millisecond(now).unwrap())
            .seconds();
        assert_eq!(super::local_utc_offset(now), expected);
        assert_eq!(super::local_utc_offset(i64::MAX), 0, "out of range");
    }

    #[cfg(feature = "local-time")]
    #[test]
    fn a_local_day_starts_at_its_first_valid_time() {
        let ms = |t: &str| t.parse::<jiff::Timestamp>().unwrap().as_millisecond();
        let santiago = || jiff::tz::TimeZone::get("America/Santiago").unwrap();
        let day = |d| Date::from_calendar_date(2026, Month::September, d).unwrap();
        // Chile's clocks go from 00:00 to 01:00 on 6 September 2026: the day starts at
        // 01:00 (UTC-3); the day before at midnight (UTC-4).
        assert_eq!(
            super::day_start_in(day(6), santiago()),
            Some(ms("2026-09-06T04:00:00Z"))
        );
        assert_eq!(
            super::day_start_in(day(5), santiago()),
            Some(ms("2026-09-05T04:00:00Z"))
        );
    }

    fn march(day: u8) -> Date {
        Date::from_calendar_date(2024, Month::March, day).unwrap()
    }

    #[cfg(feature = "mirror")]
    #[test]
    fn the_default_is_the_grid_query() {
        let query = MediaFilter::default().query(Sorting::default(), utc_day_start);
        let grid = crate::app::grid_query();
        assert_eq!((query.sort, query.order), (grid.sort, grid.order));
        assert!(query.types.is_empty() && query.text.is_none());
        assert!(MediaFilter::default().is_empty());
    }

    #[test]
    fn each_key_starts_in_its_natural_direction() {
        assert!(Sorting::by(SortKey::Taken).descending);
        assert!(!Sorting::by(SortKey::Name).descending);
        assert_eq!(Sorting::by(SortKey::Name).direction_label(), "A to Z");
        let query = MediaFilter::default().query(Sorting::by(SortKey::Size), utc_day_start);
        assert_eq!((query.sort, query.order), (RsSort::Size, SqlOrder::DESC));
    }

    #[test]
    fn sorting_keeps_its_serialized_form() {
        let json = serde_json::to_string(&Sorting::by(SortKey::Added)).unwrap();
        assert_eq!(json, r#"{"key":"added","descending":true}"#);
        let read: Sorting = serde_json::from_str(r#"{"key":"name"}"#).unwrap();
        assert_eq!(read.key, SortKey::Name);
    }

    #[test]
    fn relations_go_to_their_lists() {
        let filter = MediaFilter {
            relations: vec![
                named(Relation::Person("p1".into()), "Alice"),
                named(Relation::Tag("t1".into()), "Beach"),
                named(Relation::Serie("s1".into()), "Show"),
            ],
            tag_confidence: Some(80),
            ..Default::default()
        };
        let query = filter.query(Sorting::default(), utc_day_start);
        assert_eq!(query.people, ["p1"]);
        assert_eq!(query.tags, ["t1"]);
        assert_eq!(query.series, ["s1"]);
        assert_eq!(query.tags_confidence, Some(80));
    }

    #[test]
    fn tag_confidence_needs_a_tag() {
        let filter = MediaFilter {
            tag_confidence: Some(80),
            ..Default::default()
        };
        let query = filter.query(Sorting::default(), utc_day_start);
        assert_eq!(query.tags_confidence, None);
        assert!(filter.is_empty());
    }

    #[test]
    fn a_tag_without_a_confidence_takes_the_default() {
        let filter = MediaFilter {
            relations: vec![named(Relation::Tag("t1".into()), "Beach")],
            ..Default::default()
        };
        let query = filter.query(Sorting::default(), utc_day_start);
        assert_eq!(query.tags_confidence, Some(DEFAULT_TAG_CONFIDENCE));
        // The default needs no token.
        assert_eq!(filter.tokens().len(), 1);
    }

    fn tag(id: &str, name: &str) -> NamedTag {
        NamedTag {
            id: id.to_owned(),
            name: name.to_owned(),
        }
    }

    /// A tag is asked or left out: the last choice wins, each has its token, and the
    /// confidence is for both.
    #[test]
    fn a_tag_is_asked_or_left_out() {
        let mut filter = MediaFilter {
            tag_confidence: Some(80),
            ..Default::default()
        };
        filter.ask(named(Relation::Tag("t1".into()), "Beach"));
        filter.leave_out(tag("t2", "Rain"));
        filter.leave_out(tag("t2", "Rain"));
        let read = |filter: &MediaFilter| {
            let query = filter.query(Sorting::default(), utc_day_start);
            (query.tags, query.excluded_tags, query.tags_confidence)
        };
        let ids = |ids: &[&str]| -> Vec<String> { ids.iter().map(|i| (*i).to_owned()).collect() };
        assert_eq!(read(&filter), (ids(&["t1"]), ids(&["t2"]), Some(80)));
        let texts: Vec<String> = filter.tokens().into_iter().map(|(_, text)| text).collect();
        assert_eq!(texts, ["Beach", "Not Rain", "Tag confidence ≥ 80%"]);

        filter.leave_out(tag("t1", "Beach"));
        assert_eq!(read(&filter), (ids(&[]), ids(&["t2", "t1"]), Some(80)));
        filter.ask(named(Relation::Tag("t2".into()), "Rain"));
        assert_eq!(read(&filter), (ids(&["t2"]), ids(&["t1"]), Some(80)));

        // Set by hand in both: asked, with one token.
        filter.excluded_tags.push(tag("t2", "Rain"));
        assert_eq!(read(&filter), (ids(&["t2"]), ids(&["t1"]), Some(80)));
        assert_eq!(filter.tokens().len(), 3);

        filter.remove(&Token::Relation(Relation::Tag("t2".into())));
        filter.remove(&Token::ExcludedTag("t2".into()));
        filter.remove(&Token::ExcludedTag("t1".into()));
        assert!(filter.is_empty());
        assert_eq!(read(&filter), (ids(&[]), ids(&[]), None));
        // A person with a tag's id is another thing.
        filter.leave_out(tag("x", "Rain"));
        filter.ask(named(Relation::Person("x".into()), "Alice"));
        assert_eq!(read(&filter).1, ids(&["x"]));
    }

    #[test]
    fn a_video_codec_has_its_token() {
        let mut filter = MediaFilter {
            video_codec: " h264 ".into(),
            ..Default::default()
        };
        let query = filter.query(Sorting::by(SortKey::Duration), utc_day_start);
        assert_eq!(query.vcodec.as_deref(), Some("h264"));
        assert_eq!(
            (query.sort, query.order),
            (RsSort::Duration, SqlOrder::DESC)
        );
        assert_eq!(filter.tokens()[0].1, "Video codec H.264");
        filter.remove(&Token::VideoCodec);
        let query = filter.query(Sorting::default(), utc_day_start);
        assert!(filter.is_empty() && query.vcodec.is_none());
    }

    #[test]
    fn kinds_and_text() {
        let filter = MediaFilter {
            kind: KindFilter::Videos,
            text: "  beach ".into(),
            ..Default::default()
        };
        let query = filter.query(Sorting::default(), utc_day_start);
        assert_eq!(query.types, [FileType::Video]);
        assert_eq!(query.text.as_deref(), Some("beach"));
        let blank = MediaFilter {
            text: "   ".into(),
            ..Default::default()
        };
        assert!(blank.is_empty());
    }

    #[test]
    fn rating_at_the_top_sets_no_maximum() {
        let filter = MediaFilter {
            rating: Some((7, MAX_RATING)),
            ..Default::default()
        };
        let query = filter.query(Sorting::default(), utc_day_start);
        assert_eq!((query.min_rating, query.max_rating), (Some(7.), None));
        assert_eq!(filter.tokens()[0].1, "Rating ≥ 7");
    }

    #[test]
    fn days_include_both_ends_in_the_apps_zone() {
        let range = DayRange {
            from: Some(march(12)),
            to: Some(march(14)),
        };
        assert_eq!(range.describe(), "12 Mar 2024 – 14 Mar 2024");
        let filter = MediaFilter {
            taken: range,
            ..Default::default()
        };
        let query = filter.query(Sorting::default(), utc_day_start);
        // 2024-03-12T00:00:00Z and 2024-03-15T00:00:00Z.
        let (start, end) = (1_710_201_600_000, 1_710_460_800_000);
        assert_eq!(query.created_after, Some(start - 1));
        assert_eq!(query.created_before, Some(end));
        // A day starting an hour earlier, as in UTC+1.
        let hour = 3_600_000;
        let query = filter.query(Sorting::default(), |day| {
            utc_day_start(day).map(|ms| ms - hour)
        });
        assert_eq!(query.created_after, Some(start - hour - 1));
        assert_eq!(query.created_before, Some(end - hour));
    }

    #[test]
    fn sizes_and_durations_include_their_bounds() {
        let filter = MediaFilter {
            size_mb: Bounds {
                min: Some(1),
                max: Some(2),
            },
            duration_min: Bounds {
                min: Some(1),
                max: Some(2),
            },
            ..Default::default()
        };
        let query = filter.query(Sorting::default(), utc_day_start);
        assert_eq!(query.min_size, Some(1024 * 1024));
        assert_eq!(query.max_size, Some(3 * 1024 * 1024 - 1));
        // Strict, so that 60 s and 120 s match.
        assert_eq!(
            (query.min_duration, query.max_duration),
            (Some(59), Some(121))
        );
        assert_eq!(filter.tokens()[0].1, "Size 1–2 MB");
    }

    #[test]
    fn names_match_without_case_or_accents() {
        assert_eq!(fold("Élodie ÇA Ñu"), "elodie ca nu");
        // The name's start, a word's start, elsewhere.
        assert_eq!(match_rank("Arnaud", "arn"), Some(0));
        assert_eq!(match_rank("Jean-Arnaud", "arn"), Some(1));
        assert_eq!(match_rank("Bernard", "rna"), Some(2));
        assert_eq!(match_rank("Ma Arnaud", "  ARN "), Some(1));
        assert_eq!(match_rank("Hélène", "helene"), Some(0));
        // Decomposed: the accent apart from its letter.
        assert_eq!(fold("Ame\u{301}lie"), "amelie");
        assert_eq!(match_rank("Ame\u{301}lie", "Amélie"), Some(0));
        assert_eq!(match_rank("Arnaud", "bob"), None);
        assert_eq!(match_rank("Arnaud", "  "), None);
    }

    #[test]
    fn suggestions_go_by_kind_then_match() {
        let choices: Vec<Suggestible> = [
            named(Relation::Serie("s1".into()), "Arnold's trip"),
            named(Relation::Tag("t1".into()), "Barnyard"),
            named(Relation::Person("p1".into()), "Barnabé"),
            named(Relation::Person("p2".into()), "Jean Arnaud"),
            named(Relation::Person("p3".into()), "Arnaud"),
            named(Relation::Person("p4".into()), "Alice"),
            named(Relation::Tag("t2".into()), "Arnhem"),
        ]
        .into_iter()
        .map(Into::into)
        .collect();
        let names = |found: Vec<NamedRelation>| -> Vec<String> {
            found.into_iter().map(|n| n.name).collect()
        };
        assert_eq!(
            names(suggestions("arn", &choices, &[], 5)),
            [
                "Arnaud",
                "Jean Arnaud",
                "Barnabé",
                "Arnhem",
                "Barnyard",
                "Arnold's trip"
            ]
        );
        // At most two of each kind, without the ones picked.
        let picked = [named(Relation::Person("p3".into()), "Arnaud")];
        assert_eq!(
            names(suggestions("arn", &choices, &picked, 2)),
            [
                "Jean Arnaud",
                "Barnabé",
                "Arnhem",
                "Barnyard",
                "Arnold's trip"
            ]
        );
        assert!(suggestions("", &choices, &[], 5).is_empty());
    }

    #[test]
    fn generated_tags_are_suggested_after_the_others() {
        let tag = |id: &str, name: &str, path: &str, generated: bool| Suggestible {
            path: Some(path.into()),
            generated,
            ..named(Relation::Tag(id.into()), name).into()
        };
        let choices = [
            tag("g1", "test", "/ai/", true),
            tag("u1", "contest", "/", false),
            tag("g2", "testarossa", "/ai/", true),
        ];
        let names = |found: Vec<NamedRelation>| -> Vec<String> {
            found.into_iter().map(|n| n.name).collect()
        };
        assert_eq!(
            names(suggestions("tes", &choices, &[], 5)),
            ["contest", "test", "testarossa"]
        );
        assert_eq!(names(suggestions("tes", &choices, &[], 1)), ["contest"]);
    }

    #[test]
    fn tags_are_found_by_their_folders_and_shown_by_full_path() {
        let tag = |id: &str, name: &str, path: &str| Suggestible {
            path: Some(path.into()),
            ..named(Relation::Tag(id.into()), name).into()
        };
        let choices = [
            tag("t1", "skirt", "/cloth"),
            tag("t2", "skate", "/sport"),
            tag("t3", "shirt", "/cloth"),
            tag("t4", "sky", "/"),
            Suggestible {
                alt: vec!["Skipper".into()],
                ..named(Relation::Person("p1".into()), "Bob").into()
            },
        ];
        let names = |found: Vec<NamedRelation>| -> Vec<String> {
            found.into_iter().map(|n| n.name).collect()
        };
        // The words in any order, each in the name, another name or the folders.
        for typed in ["skirt cloth", "cloth skirt", "cloth sk"] {
            assert_eq!(
                names(suggestions(typed, &choices, &[], 5)),
                ["skirt"],
                "{typed}"
            );
        }
        assert_eq!(
            names(suggestions("cloth", &choices, &[], 5)),
            ["shirt", "skirt"]
        );
        // The best ones taken, then the tags by full path: "/cloth/skirt",
        // "/sky", "/sport/skate".
        assert_eq!(
            names(suggestions("sk", &choices, &[], 5)),
            ["Bob", "skirt", "sky", "skate"]
        );
        // Two at most: the best two by name ("skate", "skirt"), then by full path.
        assert_eq!(
            names(suggestions("sk", &choices, &[], 2)),
            ["Bob", "skirt", "skate"]
        );
    }

    #[test]
    fn a_token_removes_its_filter() {
        let mut filter = MediaFilter {
            kind: KindFilter::Photos,
            relations: vec![
                named(Relation::Person("p1".into()), "Alice"),
                named(Relation::Tag("t1".into()), "Beach"),
            ],
            ..Default::default()
        };
        let tokens: Vec<Token> = filter.tokens().into_iter().map(|(t, _)| t).collect();
        assert_eq!(tokens.len(), 3);
        filter.remove(&Token::Relation(Relation::Person("p1".into())));
        filter.remove(&Token::Kind);
        assert_eq!(filter.relations.len(), 1);
        assert_eq!(filter.kind, KindFilter::All);
    }
}
