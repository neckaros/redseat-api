//! Page parsers: what tells the description, people, tags and files of a site's pages, by
//! address. The user's own, in the browser extension's format (a file exported there
//! reads here, and back), then ours.
//!
//! Their patterns are JavaScript regular expressions, as the extension runs them
//! (`regress`): a look-behind works here too.

use std::collections::BTreeMap;
use std::sync::Arc;

use regress::{Match, Regex};
use serde::{Deserialize, Serialize};

/// What reads the pages of a site.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PageParser {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The addresses it reads: a regular expression.
    pub pattern: String,
    /// Changes to the links of the files and the thumbnail: a small picture's into the
    /// full one's, for instance.
    #[serde(skip_serializing_if = "Vec::is_empty", deserialize_with = "or_empty")]
    pub url_replacements: Vec<UrlReplacement>,
    /// Texts taken out of the description, the people and the tags.
    #[serde(skip_serializing_if = "Vec::is_empty", deserialize_with = "or_empty")]
    pub clean_text: Vec<String>,
    /// Each finds a line of it.
    #[serde(skip_serializing_if = "Vec::is_empty", deserialize_with = "or_empty")]
    pub description: Vec<Selector>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thumb: Option<Selector>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub season: Option<Selector>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub episode: Option<Selector>,
    #[serde(skip_serializing_if = "Vec::is_empty", deserialize_with = "or_empty")]
    pub series: Vec<Selector>,
    #[serde(skip_serializing_if = "Vec::is_empty", deserialize_with = "or_empty")]
    pub fixed_series: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty", deserialize_with = "or_empty")]
    pub person: Vec<Selector>,
    #[serde(skip_serializing_if = "Vec::is_empty", deserialize_with = "or_empty")]
    pub fixed_people: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty", deserialize_with = "or_empty")]
    pub tags: Vec<Selector>,
    #[serde(skip_serializing_if = "Vec::is_empty", deserialize_with = "or_empty")]
    pub fixed_tags: Vec<String>,
    /// Each finds a group of files, to add as an album.
    #[serde(skip_serializing_if = "Vec::is_empty", deserialize_with = "or_empty")]
    pub files_selectors: Vec<Selector>,
    /// What a newer app or extension writes there and this one doesn't know: kept.
    #[serde(flatten)]
    pub other: serde_json::Map<String, serde_json::Value>,
}

/// A change made to a link.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UrlReplacement {
    pub from: String,
    pub to: String,
    /// `from` is a regular expression, and `to` may name its groups (`$1`).
    pub use_regex: bool,
    /// What a newer app or extension writes there and this one doesn't know: kept.
    #[serde(flatten)]
    pub other: serde_json::Map<String, serde_json::Value>,
}

/// What finds a value in the page, and what is kept of it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Selector {
    pub selector: String,
    /// `xpath` (one element), else a CSS selector.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    /// The property of the element (or its `data-` attribute): its text by default, a
    /// file's `src`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub property: Option<String>,
    /// Only the text before its first child element.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub root_only: Option<bool>,
    /// A regular expression whose first group is kept, when it matches.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub regex: Option<String>,
    /// Only its first word.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before_space_only: Option<bool>,
    /// Texts changed, the first one of each found.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub replaces: Option<Vec<(String, String)>>,
    /// What a newer app or extension writes there and this one doesn't know: kept.
    #[serde(flatten)]
    pub other: serde_json::Map<String, serde_json::Value>,
}

/// A list the file holds as `null` is empty.
fn or_empty<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Ok(Option::deserialize(deserializer)?.unwrap_or_default())
}

const NO_PARSERS: &str = "This file holds no page parsers.";

/// The property a list of elements is read by, when its selector names none.
const HTML: &str = "innerHTML";

/// What a parser tells of a page. An editor goes through [`Self::ALL`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum ParserField {
    Description,
    Thumb,
    Season,
    Episode,
    Series,
    Person,
    Tags,
    /// Each selector finds a group of files, to add as an album.
    Files,
}

use ParserField as Field;

impl ParserField {
    pub const ALL: [ParserField; 8] = [
        Field::Description,
        Field::Thumb,
        Field::Season,
        Field::Episode,
        Field::Series,
        Field::Person,
        Field::Tags,
        Field::Files,
    ];

    fn name(self) -> &'static str {
        match self {
            Field::Description => "description",
            Field::Thumb => "thumb",
            Field::Season => "season",
            Field::Episode => "episode",
            Field::Series => "series",
            Field::Person => "person",
            Field::Tags => "tags",
            Field::Files => "files",
        }
    }

    /// Whether it has one selector at most.
    pub fn single(self) -> bool {
        matches!(self, Field::Thumb | Field::Season | Field::Episode)
    }

    /// What finds it in the page.
    pub fn selectors(self, parser: &PageParser) -> &[Selector] {
        match self {
            Field::Description => &parser.description,
            Field::Thumb => parser.thumb.as_slice(),
            Field::Season => parser.season.as_slice(),
            Field::Episode => parser.episode.as_slice(),
            Field::Series => &parser.series,
            Field::Person => &parser.person,
            Field::Tags => &parser.tags,
            Field::Files => &parser.files_selectors,
        }
    }

    /// Replaces what finds it; only the first is kept of a [`Self::single`] one.
    pub fn set_selectors(self, parser: &mut PageParser, selectors: Vec<Selector>) {
        let list = match self {
            Field::Description => &mut parser.description,
            Field::Series => &mut parser.series,
            Field::Person => &mut parser.person,
            Field::Tags => &mut parser.tags,
            Field::Files => &mut parser.files_selectors,
            Field::Thumb | Field::Season | Field::Episode => {
                let one = selectors.into_iter().next();
                match self {
                    Field::Thumb => parser.thumb = one,
                    Field::Season => parser.season = one,
                    _ => parser.episode = one,
                }
                return;
            }
        };
        *list = selectors;
    }

    /// The names every page of the parser gets, whatever it holds; `None` for a field
    /// that has none.
    pub fn fixed(self, parser: &PageParser) -> Option<&[String]> {
        match self {
            Field::Series => Some(&parser.fixed_series),
            Field::Person => Some(&parser.fixed_people),
            Field::Tags => Some(&parser.fixed_tags),
            _ => None,
        }
    }

    /// Replaces them.
    pub fn set_fixed(self, parser: &mut PageParser, names: Vec<String>) {
        match self {
            Field::Series => parser.fixed_series = names,
            Field::Person => parser.fixed_people = names,
            Field::Tags => parser.fixed_tags = names,
            _ => {}
        }
    }

    /// Every element its selectors find, not only the first.
    fn all(self) -> bool {
        matches!(
            self,
            Field::Series | Field::Person | Field::Tags | Field::Files
        )
    }

    /// What is kept of the values `selector` found.
    fn kept(self, selector: &Selector, values: &[String]) -> Vec<String> {
        let html = self.property(selector) == HTML;
        (values.iter())
            .map(|value| selector.keep(value, html))
            .filter(|value| !value.is_empty())
            .collect()
    }

    fn property(self, selector: &Selector) -> &str {
        match selector.property.as_deref() {
            Some(property) if !property.is_empty() => property,
            _ if self == Field::Files => "src",
            // Its children are only told from its text in its markup.
            _ if self.all() || selector.root_only == Some(true) => HTML,
            _ => "innerText",
        }
    }
}

/// What the page's script finds: by parser, by field, the values of each selector; `None`
/// for one that isn't a selector.
pub(super) type Values = BTreeMap<String, BTreeMap<String, Vec<Option<Vec<String>>>>>;

/// What a parser being written finds in the open page
/// ([`PageCapture::tried`](super::PageCapture::tried)).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ParserTried {
    /// Whether it reads the page: its pattern matches the address. What its selectors find
    /// is told all the same.
    pub reads_page: bool,
    /// What each selector of the field finds, as it would be kept.
    pub found: Vec<(ParserField, Vec<SelectorTried>)>,
}

/// What a selector finds.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum SelectorTried {
    /// Nothing, when empty.
    Found(Vec<String>),
    /// The page can't read it: it isn't a selector.
    Unreadable,
}

/// What the parsers tell of a page.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct Parsed {
    pub description: Option<String>,
    pub thumbnail: Option<String>,
    pub people: Vec<String>,
    pub tags: Vec<String>,
    pub series: Vec<String>,
    pub season: Option<u32>,
    pub episode: Option<u32>,
    /// The files of each group: the link found, and the one to add.
    pub groups: Vec<Vec<(String, String)>>,
}

struct Compiled {
    parser: PageParser,
    /// `None` when it isn't one, or is empty: the parser reads no page.
    pattern: Option<Regex>,
    replacements: Vec<Replacement>,
}

enum Replacement {
    Text(String, String),
    Regex(Regex, String),
}

/// The user's parsers, then ours. Cheap to clone.
#[derive(Clone)]
pub struct PageParsers {
    own: Vec<PageParser>,
    compiled: Arc<[Compiled]>,
}

impl std::fmt::Debug for PageParsers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("PageParsers").field(&self.own).finish()
    }
}

impl PartialEq for PageParsers {
    fn eq(&self, other: &Self) -> bool {
        self.own == other.own
    }
}

impl Default for PageParsers {
    fn default() -> Self {
        PageParsers::new(Vec::new())
    }
}

impl PageParsers {
    /// The user's parsers, in their order. One with the id of one of ours replaces it.
    pub fn new(own: Vec<PageParser>) -> PageParsers {
        let ours = built_in().into_iter();
        let compiled = (own.iter().cloned())
            .chain(ours.filter(|parser| own.iter().all(|own| own.id != parser.id)))
            .map(Compiled::new)
            .collect();
        PageParsers { own, compiled }
    }

    /// The user's, as [`Self::to_json`] (or the extension's export) wrote them: a list,
    /// or one alone.
    pub fn from_json(text: &str) -> Result<PageParsers, String> {
        let mut parsers = PageParsers::default();
        parsers.import(text)?;
        Ok(parsers)
    }

    /// The user's, as an app kept them with [`Self::to_json`]. Unlike a file's, they are not
    /// checked: one that can't be used (a newer app's) must not hide the others.
    pub fn from_kept(text: &str) -> Result<PageParsers, String> {
        let own = serde_json::from_str(text).map_err(|error| error.to_string())?;
        Ok(PageParsers::new(own))
    }

    /// The parsers of a file the user imports, to [`Self::merge`] with theirs, and what to
    /// say once that is done: "2 page parsers imported.".
    pub fn from_export(text: &str) -> Result<(PageParsers, String), String> {
        let parsers = PageParsers::from_json(text)?;
        let said = match parsers.own.len() {
            0 => return Err(NO_PARSERS.to_owned()),
            1 => "1 page parser imported.".to_owned(),
            count => format!("{count} page parsers imported."),
        };
        Ok((parsers, said))
    }

    /// The user's parsers as the extension exports them: to keep, or to a file.
    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(&self.own).unwrap_or_else(|_| "[]".to_owned())
    }

    /// The user's parsers, ours left out.
    pub fn own(&self) -> &[PageParser] {
        &self.own
    }

    /// Adds a parser, or replaces the user's of the same id.
    pub fn put(&mut self, parser: PageParser) {
        self.put_all(vec![parser]);
    }

    /// The user's of that id.
    pub fn get(&self, id: &str) -> Option<&PageParser> {
        self.own.iter().find(|parser| parser.id == id)
    }

    /// The user's that `typed` looks for, by their name or their addresses: all when it is
    /// empty.
    pub fn search(&self, typed: &str) -> Vec<&PageParser> {
        let typed = typed.trim().to_lowercase();
        (self.own.iter())
            .filter(|parser| parser.matches(&typed))
            .collect()
    }

    /// Adds the user's of `more`, each replacing the one of its id.
    pub fn merge(&mut self, more: &PageParsers) {
        self.put_all(more.own.clone());
    }

    pub fn remove(&mut self, id: &str) {
        let mut own = std::mem::take(&mut self.own);
        own.retain(|parser| parser.id != id);
        *self = PageParsers::new(own);
    }

    /// Adds the parsers of an exported file, one or a list, replacing the user's of the
    /// same ids. How many it holds; what is wrong with it otherwise, nothing added.
    pub fn import(&mut self, text: &str) -> Result<usize, String> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum File {
            List(Vec<PageParser>),
            One(Box<PageParser>),
        }
        let text = text.trim_start_matches('\u{feff}');
        let parsers = match serde_json::from_str(text) {
            Ok(File::List(parsers)) => parsers,
            Ok(File::One(parser)) => vec![*parser],
            Err(_) => return Err(NO_PARSERS.to_owned()),
        };
        for parser in &parsers {
            if parser.id.is_empty() || parser.pattern.is_empty() {
                return Err("A page parser of this file has no id or no address.".to_owned());
            }
            if let Some(problem) = parser.problem() {
                return Err(format!("{}: {problem}", parser.label()));
            }
        }
        let count = parsers.len();
        self.put_all(parsers);
        Ok(count)
    }

    fn put_all(&mut self, parsers: Vec<PageParser>) {
        let mut own = std::mem::take(&mut self.own);
        for parser in parsers {
            match own.iter_mut().find(|own| own.id == parser.id) {
                Some(before) => *before = parser,
                None => own.push(parser),
            }
        }
        *self = PageParsers::new(own);
    }

    fn matching<'a>(&'a self, page: &'a str) -> impl Iterator<Item = &'a Compiled> {
        (self.compiled.iter())
            .filter(move |p| p.pattern.as_ref().is_some_and(|r| r.find(page).is_some()))
    }

    /// `url` of a file of `page`, as its parsers change it.
    pub fn replace_url(&self, page: &str, url: &str) -> String {
        (self.matching(page)).fold(url.to_owned(), |url, parser| parser.replace_url(&url))
    }

    /// What to ask the page's script: the selectors of the parsers of `page`, as JSON.
    pub(super) fn asked(&self, page: &str) -> String {
        asked(self.matching(page).map(|compiled| &compiled.parser))
    }

    /// What the parsers of `page` make of the values its script found. The first parser
    /// to tell a description, a thumbnail, a season or an episode has the word; their
    /// people, tags, series and files go together.
    pub(super) fn parse(&self, page: &str, values: &Values) -> Parsed {
        let mut parsed = Parsed::default();
        for compiled in self.matching(page) {
            let parser = &compiled.parser;
            let found = |field: Field| -> Vec<Vec<String>> {
                let raw = values.get(&parser.id).and_then(|v| v.get(field.name()));
                let raw = raw.map(Vec::as_slice).unwrap_or_default();
                (field.selectors(parser).iter().zip(raw))
                    .map(|(selector, raw)| field.kept(selector, raw.as_deref().unwrap_or_default()))
                    .collect()
            };
            let first = |field| found(field).into_iter().flatten().next();
            let named = |list: &mut Vec<String>, field, fixed: &[String]| {
                let names = found(field).into_iter().flatten();
                extend(list, names.chain(fixed.iter().cloned()));
            };
            if parsed.description.is_none() {
                let lines: Vec<String> = found(Field::Description).into_iter().flatten().collect();
                parsed.description = (!lines.is_empty()).then(|| lines.join("\n"));
            }
            if parsed.thumbnail.is_none() {
                parsed.thumbnail = first(Field::Thumb)
                    .and_then(|link| super::web_url(&link, Some(page)))
                    .map(|url| compiled.replace_url(url.as_str()));
            }
            parsed.season = (parsed.season).or_else(|| number(&first(Field::Season)?));
            parsed.episode = (parsed.episode).or_else(|| number(&first(Field::Episode)?));
            named(&mut parsed.people, Field::Person, &parser.fixed_people);
            named(&mut parsed.series, Field::Series, &parser.fixed_series);
            named(&mut parsed.tags, Field::Tags, &parser.fixed_tags);
            for links in found(Field::Files) {
                let mut group: Vec<(String, String)> = Vec::new();
                // Whole before it is changed: a lazy image's may be written without its site.
                let links = links.iter().filter_map(|l| super::web_url(l, Some(page)));
                for found in links.map(String::from) {
                    let url = compiled.replace_url(&found);
                    if !url.is_empty() && group.iter().all(|(_, known)| *known != url) {
                        group.push((found, url));
                    }
                }
                if !group.is_empty() {
                    parsed.groups.push(group);
                }
            }
            for text in &parser.clean_text {
                let texts = (parsed.description.iter_mut())
                    .chain(&mut parsed.people)
                    .chain(&mut parsed.tags);
                for value in texts {
                    *value = without(value, text);
                }
            }
            parsed.description = parsed.description.filter(|text| !text.is_empty());
            parsed.people.retain(|name| !name.is_empty());
            parsed.tags.retain(|name| !name.is_empty());
        }
        parsed
    }
}

/// The name of a file exporting the parser called `label`, or all of them.
pub fn export_name(label: Option<&str>) -> String {
    let Some(label) = label else {
        return "page-parsers.json".to_owned();
    };
    let safe = |c: char| {
        if c.is_alphanumeric() || "-_.".contains(c) {
            c
        } else {
            '-'
        }
    };
    format!(
        "parser-{}.json",
        label.chars().map(safe).collect::<String>()
    )
}

/// What to ask the page's script for `parsers`, as JSON.
fn asked<'a>(parsers: impl Iterator<Item = &'a PageParser>) -> String {
    #[derive(Serialize)]
    struct Asked<'a> {
        id: &'a str,
        fields: BTreeMap<&'static str, Vec<AskedSelector<'a>>>,
    }
    #[derive(Serialize)]
    struct AskedSelector<'a> {
        selector: &'a str,
        method: Option<&'a str>,
        property: &'a str,
        all: bool,
    }
    let asked: Vec<Asked> = parsers
        .map(|parser| {
            let fields = (Field::ALL.into_iter())
                .map(|field| {
                    let selectors = (field.selectors(parser).iter())
                        .map(|selector| AskedSelector {
                            selector: &selector.selector,
                            method: selector.method.as_deref(),
                            property: field.property(selector),
                            all: field.all(),
                        })
                        .collect();
                    (field.name(), selectors)
                })
                .collect();
            Asked {
                id: &parser.id,
                fields,
            }
        })
        .collect();
    serde_json::to_string(&asked).unwrap_or_else(|_| "[]".to_owned())
}

/// `value` once a parser took `text` out of it.
fn without(value: &str, text: &str) -> String {
    value.replacen(text, "", 1).trim().to_owned()
}

/// Adds those `list` does not have yet.
fn extend(list: &mut Vec<String>, more: impl Iterator<Item = String>) {
    for one in more {
        if !one.is_empty() && !list.contains(&one) {
            list.push(one);
        }
    }
}

/// The number a text starts with, as JavaScript's `parseInt`: "3 of 12" is 3.
fn number(text: &str) -> Option<u32> {
    let text = text.trim_start();
    let end = text.find(|c: char| !c.is_ascii_digit());
    text[..end.unwrap_or(text.len())].parse().ok()
}

impl PageParser {
    /// A new one, reading the site of `page`, for the user to complete.
    pub fn of_site(id: String, page: &str) -> PageParser {
        let page = super::web_url(page, None);
        let site = (page.as_ref().and_then(|page| page.host_str()))
            .map(|host| host.strip_prefix("www.").unwrap_or(host))
            .unwrap_or_default();
        let pattern = match site {
            "" => String::new(),
            site => {
                // An IPv6 address has brackets.
                let site = (site.replace('.', r"\."))
                    .replace('[', r"\[")
                    .replace(']', r"\]");
                format!(r"^https?://([^/]+\.)?{site}(:\d+)?/")
            }
        };
        PageParser {
            id,
            name: Some(site.to_owned()),
            pattern,
            ..Default::default()
        }
    }

    /// The parser alone, as the extension exports one.
    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_else(|_| "{}".to_owned())
    }

    /// What to ask the page's script to try it, whatever pages it reads.
    pub(super) fn asked(&self) -> String {
        asked(std::iter::once(self))
    }

    /// What it makes of the values the script of `page` found for it.
    pub(super) fn tried(&self, page: &str, values: &Values) -> ParserTried {
        let compiled = Compiled::new(self.clone());
        // Each text is taken once out of the whole description, not out of each line.
        let mut left: Vec<&String> = self.clean_text.iter().collect();
        let found = (Field::ALL.into_iter())
            .map(|field| {
                let raw = values.get(&self.id).and_then(|v| v.get(field.name()));
                let raw = raw.map(Vec::as_slice).unwrap_or_default();
                let tried = (field.selectors(self).iter().zip(raw)).map(|(selector, raw)| {
                    let Some(raw) = raw else {
                        return SelectorTried::Unreadable;
                    };
                    let kept = field.kept(selector, raw).into_iter();
                    let mut values = Vec::new();
                    match field {
                        Field::Thumb | Field::Files => {
                            let links = kept.filter_map(|link| super::web_url(&link, Some(page)));
                            extend(
                                &mut values,
                                links.map(|link| compiled.replace_url(link.as_str())),
                            );
                        }
                        Field::Season | Field::Episode => {
                            let numbers = kept.filter_map(|text| Some(number(&text)?.to_string()));
                            extend(&mut values, numbers);
                        }
                        Field::Series => extend(&mut values, kept),
                        Field::Description => {
                            let cleaned = kept.map(|mut line| {
                                left.retain(|text| {
                                    let there = line.contains(text.as_str());
                                    if there {
                                        line = without(&line, text);
                                    }
                                    !there
                                });
                                line
                            });
                            extend(&mut values, cleaned);
                        }
                        Field::Person | Field::Tags => extend(
                            &mut values,
                            kept.map(|value| {
                                (self.clean_text.iter())
                                    .fold(value, |value, text| without(&value, text))
                            }),
                        ),
                    }
                    SelectorTried::Found(values)
                });
                (field, tried.collect())
            })
            .collect();
        ParserTried {
            reads_page: (compiled.pattern).is_some_and(|pattern| pattern.find(page).is_some()),
            found,
        }
    }

    /// Whether it has `typed`, in lower case, in its name or its addresses: written as an
    /// address is, or as its regular expression.
    fn matches(&self, typed: &str) -> bool {
        let addresses = self.pattern.to_lowercase();
        self.label().to_lowercase().contains(typed)
            || addresses.contains(typed)
            || addresses.replace('\\', "").contains(typed)
    }

    /// Its name, else its id.
    pub fn label(&self) -> &str {
        (self.name.as_deref())
            .filter(|name| !name.is_empty())
            .unwrap_or(&self.id)
    }

    /// What is wrong with its regular expressions, if one doesn't read.
    pub fn problem(&self) -> Option<String> {
        let selectors = Field::ALL.into_iter().flat_map(|f| f.selectors(self));
        let replacements = self.url_replacements.iter().filter(|r| r.use_regex);
        std::iter::once(&self.pattern)
            .chain(replacements.map(|r| &r.from))
            .chain(selectors.filter_map(|s| s.regex.as_ref()))
            .find_map(|regex| {
                let error = Regex::new(regex).err()?;
                Some(format!("“{regex}” isn’t a regular expression ({error})."))
            })
    }
}

impl Selector {
    /// What is kept of a `value` found, `html` when it is markup.
    fn keep(&self, value: &str, html: bool) -> String {
        let mut value = value.to_owned();
        if self.root_only == Some(true) {
            value = value
                .split('<')
                .next()
                .unwrap_or_default()
                .trim()
                .to_owned();
        }
        if self.before_space_only == Some(true) {
            let word = value.trim_start().split([' ', '\n']).next();
            value = word.unwrap_or_default().to_owned();
        }
        let regex = (self.regex.as_deref()).filter(|regex| !regex.is_empty());
        if let Some(regex) = regex.and_then(|regex| Regex::new(regex).ok())
            && let Some(group) = regex.find(&value).and_then(|found| found.group(1))
            && !group.is_empty()
        {
            value = value[group].to_owned();
        }
        for (from, to) in self.replaces.iter().flatten() {
            value = value.replacen(from.as_str(), to, 1);
        }
        if html {
            value = without_tags(&value);
            // All that markup escapes in a text; `&amp;` last: "&amp;lt;" says "&lt;".
            for (from, to) in [
                ("&nbsp;", " "),
                ("&lt;", "<"),
                ("&gt;", ">"),
                ("&amp;", "&"),
            ] {
                value = value.replace(from, to);
            }
        }
        value.trim().to_owned()
    }
}

/// The text of a markup: what is left of it once a parser took its part.
fn without_tags(html: &str) -> String {
    let mut text = String::new();
    let mut rest = html;
    while let Some(start) = rest.find('<') {
        let Some(end) = rest[start..].find('>') else {
            break;
        };
        text.push_str(&rest[..start]);
        rest = &rest[start + end + 1..];
    }
    text + rest
}

impl Compiled {
    fn new(parser: PageParser) -> Compiled {
        let replacements = (parser.url_replacements.iter())
            .filter(|replacement| !replacement.from.is_empty())
            .filter_map(
                |UrlReplacement {
                     from,
                     to,
                     use_regex,
                     ..
                 }| {
                    Some(if *use_regex {
                        Replacement::Regex(Regex::new(from).ok()?, to.clone())
                    } else {
                        Replacement::Text(from.clone(), to.clone())
                    })
                },
            )
            .collect();
        Compiled {
            pattern: (Some(&parser.pattern).filter(|pattern| !pattern.is_empty()))
                .and_then(|pattern| Regex::new(pattern).ok()),
            replacements,
            parser,
        }
    }

    fn replace_url(&self, url: &str) -> String {
        (self.replacements.iter()).fold(url.to_owned(), |url, replacement| match replacement {
            Replacement::Text(from, to) => url.replace(from.as_str(), to),
            Replacement::Regex(from, to) => {
                let mut replaced = String::new();
                let mut end = 0;
                for found in from.find_iter(&url) {
                    replaced.push_str(&url[end..found.start()]);
                    expand(to, &url, &found, &mut replaced);
                    end = found.end();
                }
                replaced.push_str(&url[end..]);
                replaced
            }
        })
    }
}

/// Writes `template` as JavaScript's `replace` does: `$1` to `$99` are the groups of
/// `found` (nothing for one that matched nothing), `$&` all of it, `$$` a dollar.
fn expand(template: &str, url: &str, found: &Match, into: &mut String) {
    let mut rest = template;
    while let Some(at) = rest.find('$') {
        into.push_str(&rest[..at]);
        rest = &rest[at + 1..];
        // Two digits when there are that many groups, else one.
        let group = [2, 1].into_iter().find_map(|digits| {
            let text = rest.get(..digits)?;
            let digit = text.bytes().all(|byte| byte.is_ascii_digit());
            let group = text.parse::<usize>().ok().filter(|_| digit)?;
            (1..=found.captures.len())
                .contains(&group)
                .then_some((digits, group))
        });
        if let Some((digits, group)) = group {
            into.push_str(found.group(group).map_or("", |range| &url[range]));
            rest = &rest[digits..];
        } else if let Some(after) = rest.strip_prefix('&') {
            into.push_str(&url[found.range()]);
            rest = after;
        } else {
            into.push('$');
            rest = rest.strip_prefix('$').unwrap_or(rest);
        }
    }
    into.push_str(rest);
}

/// Ours: the extension's.
fn built_in() -> Vec<PageParser> {
    let selector = |selector: &str| Selector {
        selector: selector.to_owned(),
        ..Default::default()
    };
    let content = |css: &str| Selector {
        property: Some("content".to_owned()),
        ..selector(css)
    };
    vec![
        PageParser {
            id: "twitter-status".to_owned(),
            name: Some("X".to_owned()),
            pattern: r"^https://([^./]+\.)?(x|twitter)\.com/[^/]+/status/".to_owned(),
            description: vec![selector(r#"div[data-testid="tweetText"]"#)],
            ..Default::default()
        },
        PageParser {
            id: "instagram-post".to_owned(),
            name: Some("Instagram".to_owned()),
            pattern: r"^https://www\.instagram\.com/p/".to_owned(),
            description: vec![content(r#"meta[name="description"]"#)],
            person: vec![Selector {
                regex: Some(r"\(@([a-zA-Z0-9_.]+)\)".to_owned()),
                ..content(r#"meta[name="twitter:title"]"#)
            }],
            ..Default::default()
        },
    ]
}
