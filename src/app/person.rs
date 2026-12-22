//! A person's page, as the apps show it: who they are (names, type, life, country,
//! bio, links) and what the library holds of them: the photos they are in, the movies
//! or shows they play in or made, or the books they wrote or are a character of.
//!
//! [`ServerCopy::person_page`] reads it from the copy, offline too: read it again when
//! a [`super::Change`] of the library comes. [`ServerCopy::social_url`] gives the
//! address of one of their links, and [`ServerCopy::update_person`] changes them
//! through the copy's action queue ([`PersonForm`] makes the change from an edit
//! form).

use crate::client::now_ms;
use crate::error::{Error, Result};
use crate::library::MediaItem;
use crate::mirror::{Action, PersonChange};
use crate::types::library::LibraryType;
use crate::types::media::MediaQuery;
use crate::types::other_ids::OtherIds;
use crate::types::person::{Person, PersonType, PersonWithRoles};
use rs_plugin_common_interfaces::Gender;
use rs_plugin_common_interfaces::url::RsLink;

use super::books::{BookTile, Bookshelf};
use super::catalog::{Catalog, Tile};
use super::details::{Chip, Names};
use super::{ServerCopy, details, edit, grid_query, text};

/// The photos of a person a page shows: the newest.
pub const RECENT_PHOTOS: usize = 24;

/// A person's page.
#[derive(Debug, Clone, PartialEq)]
pub struct PersonPage {
    pub person: Person,
    pub name: String,
    /// Their other names, without their name.
    pub aka: Vec<String>,
    /// What they are: "Actor", "Author", a type of the library's own as written.
    pub kind: Option<String>,
    /// "Born Mar 12, 1980 · 45", "Mar 12, 1920 – May 3, 1990 · aged 70", "Died May
    /// 3, 1990".
    pub life: Option<String>,
    /// As stored (a code or a name).
    pub country: Option<String>,
    /// Their bio, in paragraphs.
    pub bio: Vec<String>,
    pub socials: Vec<SocialLink>,
    /// Their tags, by name ([`details::person_tags`]): a tag filter finds the medias they
    /// are on by them.
    pub tags: Vec<Chip>,
    /// What the library holds of them.
    pub works: PersonWorks,
}

/// One of a person's links.
#[derive(Debug, Clone, PartialEq)]
pub struct SocialLink {
    /// The web app's `linkString`: the platform, or a link's host without `www.`.
    pub label: String,
    pub link: RsLink,
    /// Its address when known without the server (a `link` to an http(s) URL);
    /// [`ServerCopy::social_url`] asks the server's plugins for the others.
    pub url: Option<String>,
}

/// What a library holds of a person, by the library's kind.
#[derive(Debug, Clone, PartialEq)]
pub enum PersonWorks {
    /// A photos library (or another kind but movies, shows and books): how many
    /// medias they are in, and the newest ones ([`RECENT_PHOTOS`]) in the grid's order.
    Photos {
        count: usize,
        recent: Vec<MediaItem>,
    },
    /// A movies or shows library: the titles they are in the cast or crew of, the
    /// latest released first.
    Titles(Vec<TitleCredit>),
    /// A books library: the books they wrote or are a character of, the latest
    /// published first.
    Books(Vec<BookCredit>),
}

/// A title of a person, as the catalog's grid shows it, with what they are in it.
#[derive(Debug, Clone, PartialEq)]
pub struct TitleCredit {
    pub tile: Tile,
    /// "Actor · as Tyler Durden", "Director"; `None` when the title names them
    /// without a role.
    pub role: Option<String>,
}

/// A book of a person, as the bookshelf shows it, with what they are in it.
#[derive(Debug, Clone, PartialEq)]
pub struct BookCredit {
    pub tile: BookTile,
    /// "Author" or "Character".
    pub role: String,
}

/// A person's page from the person and what the library holds of them, at `now`
/// (Unix ms: their age). `names` names their tags.
pub fn person_page(person: Person, works: PersonWorks, names: &Names, now: i64) -> PersonPage {
    let name = person.name.trim().to_owned();
    PersonPage {
        aka: aka(&person),
        kind: person.kind.as_ref().and_then(kind_label),
        life: life_line(person.birthday, person.death, now),
        country: (person.country.as_deref())
            .map(str::trim)
            .filter(|c| !c.is_empty())
            .map(str::to_owned),
        bio: text::paragraphs(person.bio.as_deref().unwrap_or_default()),
        socials: (person.socials.iter().flatten())
            .cloned()
            .map(social_link)
            .collect(),
        tags: details::person_tags(&person, names),
        works,
        name,
        person,
    }
}

/// A person's other names, trimmed, each once (without case), without their name.
pub fn aka(person: &Person) -> Vec<String> {
    edit::other_names(&person.name, &person.alt)
}

/// A person's type as a label: the canonical ones by name, a library's own as
/// written; `None` when empty.
pub fn kind_label(kind: &PersonType) -> Option<String> {
    let label = kind.as_str().trim();
    (!label.is_empty()).then(|| label.to_owned())
}

/// A day of a person's life: a date of 0 is none (the phone app clears a date with
/// it).
fn life_day(millis: Option<i64>) -> Option<time::Date> {
    let millis = millis.filter(|m| *m != 0)?;
    let date = time::OffsetDateTime::from_unix_timestamp(millis.div_euclid(1000)).ok()?;
    Some(date.date())
}

/// Full years from `from` to `to`, in UTC.
fn years(from: time::Date, to: time::Date) -> i32 {
    let before_anniversary =
        (u8::from(to.month()), to.day()) < (u8::from(from.month()), from.day());
    to.year() - from.year() - i32::from(before_anniversary)
}

/// When a person lived (dates in Unix ms, days in UTC): "Born Mar 12, 1980 · 45",
/// "Mar 12, 1920 – May 3, 1990 · aged 70", "Died May 3, 1990". `None` without a date.
pub fn life_line(birthday: Option<i64>, death: Option<i64>, now: i64) -> Option<String> {
    let born = life_day(birthday);
    let died = life_day(death);
    let day = |millis: Option<i64>| text::day(millis.unwrap_or_default());
    match (born, died) {
        (Some(born), Some(died)) => {
            let span = format!("{} – {}", day(birthday), day(death));
            let age = years(born, died);
            Some(if age >= 0 {
                format!("{span} · aged {age}")
            } else {
                span
            })
        }
        (Some(born), None) => {
            let line = format!("Born {}", day(birthday));
            let age = life_day(Some(now)).map(|today| years(born, today));
            Some(match age.filter(|age| *age >= 0) {
                Some(age) => format!("{line} · {age}"),
                None => line,
            })
        }
        (None, Some(_)) => Some(format!("Died {}", day(death))),
        (None, None) => None,
    }
}

/// One of a person's links, with its label and its address when known
/// ([`details::origin`]).
pub fn social_link(link: RsLink) -> SocialLink {
    let origin = details::origin(&link);
    SocialLink {
        label: origin.label,
        url: origin.url,
        link,
    }
}

/// What a person is in a title from their credit: their roles, then the characters
/// they play ("Actor · as Tyler Durden", "Director, Writer"). `None` when it says
/// neither.
pub fn credit_role(credit: &PersonWithRoles) -> Option<String> {
    let roles: Vec<&str> = (credit.roles.iter().flatten())
        .map(|role| role.as_str().trim())
        .filter(|role| !role.is_empty())
        .collect();
    let characters: Vec<&str> = (credit.characters.iter().flatten())
        .map(|c| c.trim())
        .filter(|c| !c.is_empty())
        .collect();
    let mut parts = Vec::new();
    if !roles.is_empty() {
        parts.push(roles.join(", "));
    }
    if !characters.is_empty() {
        parts.push(format!("as {}", characters.join(", ")));
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// The titles of a catalog `person` is in, with their role ([`Catalog::credits`]).
pub fn title_credits(catalog: &Catalog, person: &str) -> Vec<TitleCredit> {
    (catalog.credits(person).into_iter())
        .map(|(tile, credit)| TitleCredit {
            role: credit.as_ref().and_then(credit_role),
            tile,
        })
        .collect()
}

/// The books of a bookshelf `person` wrote or is a character of
/// ([`Bookshelf::credits`]).
pub fn book_credits(shelf: &Bookshelf, person: &str) -> Vec<BookCredit> {
    (shelf.credits(person).into_iter())
        .map(|(tile, role)| BookCredit {
            tile,
            role: role.as_str().to_owned(),
        })
        .collect()
}

/// A person's edit form as typed, filled from the person read from the copy
/// ([`PersonForm::new`]); [`PersonForm::change`] is what it changes.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PersonForm {
    pub name: String,
    /// Their other names ([`aka`]).
    pub aka: Vec<String>,
    pub kind: Option<PersonType>,
    pub bio: String,
    /// Unix ms.
    pub birthday: Option<i64>,
    /// Unix ms.
    pub death: Option<i64>,
    pub gender: Option<Gender>,
    pub country: String,
    pub imdb: String,
    pub slug: String,
    /// A number, as typed ([`Self::problem`]).
    pub tmdb: String,
    /// A number, as typed.
    pub trakt: String,
    /// Their ids in other sources, `source:id`.
    pub otherids: Vec<String>,
}

impl PersonForm {
    pub fn new(person: &Person) -> PersonForm {
        PersonForm {
            name: person.name.clone(),
            aka: aka(person),
            kind: person.kind.clone(),
            bio: person.bio.clone().unwrap_or_default(),
            birthday: person.birthday.filter(|d| *d != 0),
            death: person.death.filter(|d| *d != 0),
            gender: person.gender.clone(),
            country: person.country.clone().unwrap_or_default(),
            imdb: edit::typed(person.imdb.as_ref()),
            slug: edit::typed(person.slug.as_ref()),
            tmdb: edit::typed(person.tmdb),
            trakt: edit::typed(person.trakt),
            otherids: edit::ids(&person.otherids),
        }
    }

    /// What is wrong with a number typed: the field's message, else `None`.
    pub fn problem(&self) -> Option<&'static str> {
        edit::problem([
            (edit::is_whole::<u64>(&self.tmdb), edit::TMDB),
            (edit::is_whole::<u64>(&self.trakt), edit::TRAKT),
        ])
    }

    /// What it changes in `person` (as read from the copy): the fields that differ,
    /// the other names added and removed (kept in order in the queue, like the phone
    /// app's). An emptied name changes nothing; a type, a gender or a number cannot be
    /// cleared (the server cannot clear a field), nor does a number that does not read
    /// change anything ([`Self::problem`]); an emptied date goes as 0, as the phone app
    /// sends it. Queue it with [`ServerCopy::update_person`].
    pub fn change(&self, person: &Person) -> PersonChange {
        let before = PersonForm::new(person);
        let mut change = PersonChange::default();
        let name = self.name.trim();
        if !name.is_empty() && name != person.name {
            change.name = Some(name.to_owned());
        }
        (change.add_alts, change.remove_alts) =
            edit::names_changed(&self.aka, &before.aka, &person.alt);
        if self.kind.is_some() && self.kind != before.kind {
            change.kind = self.kind.clone();
        }
        let bio = self.bio.trim();
        if bio != before.bio.trim() {
            change.bio = Some(bio.to_owned());
        }
        if self.birthday != before.birthday {
            change.birthday = Some(self.birthday.unwrap_or(0));
        }
        if self.death != before.death {
            change.death = Some(self.death.unwrap_or(0));
        }
        if self.gender.is_some() && self.gender != before.gender {
            change.gender = self.gender.clone();
        }
        let country = self.country.trim();
        if country != before.country.trim() {
            change.country = Some(country.to_owned());
        }
        change.imdb = edit::text(&self.imdb, &before.imdb);
        change.slug = edit::text(&self.slug, &before.slug);
        change.tmdb = edit::whole(&self.tmdb, person.tmdb);
        change.trakt = edit::whole(&self.trakt, person.trakt);
        change.otherids = edit::list(&self.otherids, &before.otherids).map(OtherIds);
        change
    }
}

impl ServerCopy {
    /// A person's page, from the copy (offline too). `None` when the copy does not
    /// have them.
    pub async fn person_page(&self, library: &str, id: &str) -> Result<Option<PersonPage>> {
        let Some(person) = self.person(library, id).await? else {
            return Ok(None);
        };
        let kind = self.mirror().library(library).await?.map(|l| l.kind);
        let works = match kind {
            Some(LibraryType::Movies | LibraryType::Shows) => {
                let catalog = self.catalog(library).await?;
                let titles = catalog.map(|catalog| title_credits(&catalog, id));
                PersonWorks::Titles(titles.unwrap_or_default())
            }
            Some(LibraryType::Books) => {
                let shelf = self.bookshelf(library).await?;
                let books = shelf.map(|shelf| book_credits(&shelf, id));
                PersonWorks::Books(books.unwrap_or_default())
            }
            _ => {
                let query = MediaQuery {
                    people: vec![id.to_owned()],
                    ..grid_query()
                };
                let count = self.count(library, &query).await?;
                PersonWorks::Photos {
                    count: usize::try_from(count).unwrap_or(usize::MAX),
                    recent: self.medias(library, &query, 0, RECENT_PHOTOS).await?,
                }
            }
        };
        // The tags alone: nothing else of the names is read for the page.
        let tags = match person.tags.as_ref().is_some_and(|tags| !tags.is_empty()) {
            true => self.tags(library).await?,
            false => Vec::new(),
        };
        let names = Names::new(vec![], tags, vec![], vec![], vec![]);
        Ok(Some(person_page(person, works, &names, now_ms())))
    }

    /// The address of a person's link: at once when known ([`SocialLink::url`]), else
    /// from the library's URL plugins on the server (`NotFound` when none knows its
    /// platform). Pass the link as the page gives it (decrypted in an encrypted
    /// library).
    pub async fn social_url(&self, library: &str, link: &RsLink) -> Result<String> {
        if let Some(url) = details::origin(link).url {
            return Ok(url);
        }
        let api = (self.mirror().library_api(library)).ok_or_else(|| Error::Network {
            message: "Connect to the server to open this link.".to_owned(),
            path: None,
        })?;
        api.expand_link(link).await
    }

    /// Changes a person: in the copy at once, on the server when it can be reached
    /// (the copy's action queue, offline too; the server's admin role). Nothing for an
    /// empty change. See [`PersonChange`] for a pasted URL and encrypted libraries.
    pub async fn update_person(
        &self,
        library: &str,
        person: &str,
        change: PersonChange,
    ) -> Result<()> {
        if change.is_empty() {
            return Ok(());
        }
        let action = Action::PersonUpdate {
            person: person.to_owned(),
            data: Box::new(change),
        };
        self.queue(library, vec![action]).await
    }

    /// Gives a person a tag of the library, like [`Self::update_person`]: what a tag
    /// filter finds changes at once, their medias do not.
    pub async fn add_person_tag(&self, library: &str, person: &str, tag: &str) -> Result<()> {
        let change = PersonChange {
            add_tags: Some(vec![tag.to_owned()]),
            ..Default::default()
        };
        self.update_person(library, person, change).await
    }

    /// Takes a tag off a person, like [`Self::add_person_tag`].
    pub async fn remove_person_tag(&self, library: &str, person: &str, tag: &str) -> Result<()> {
        let change = PersonChange {
            remove_tags: Some(vec![tag.to_owned()]),
            ..Default::default()
        };
        self.update_person(library, person, change).await
    }
}

#[cfg(test)]
mod tests;
