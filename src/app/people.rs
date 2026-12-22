//! A library's people as a list screen shows them: the named ones, grouped by type,
//! gender or tag when asked ([`PeopleGrouping`]), then the ones made from a group of
//! faces and not named yet, the most seen first.
//!
//! [`ServerCopy::people_shelf`] reads them from the copy, offline too: read it again
//! when a [`super::Change`] of the library comes. [`PeopleShelf::list`] then gives what
//! shows for a search and a grouping, without reading anything.

use std::cmp::Reverse;
use std::collections::BTreeMap;

use rs_plugin_common_interfaces::Gender;
use serde::{Deserialize, Serialize};

use crate::error::Result;
use crate::types::person::Person;
use crate::types::tag::Tag;

use super::ServerCopy;
use super::details::{self, Names};
use super::filter::fold;
use super::person::kind_label;

/// What the named people are grouped by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PeopleGrouping {
    /// One list, by name.
    #[default]
    None,
    Type,
    Gender,
    /// Someone with several tags shows under each.
    Tag,
}

impl PeopleGrouping {
    pub const ALL: [PeopleGrouping; 4] = [
        PeopleGrouping::None,
        PeopleGrouping::Type,
        PeopleGrouping::Gender,
        PeopleGrouping::Tag,
    ];

    pub fn label(self) -> &'static str {
        match self {
            PeopleGrouping::None => "None",
            PeopleGrouping::Type => "Type",
            PeopleGrouping::Gender => "Gender",
            PeopleGrouping::Tag => "Tag",
        }
    }

    /// The last group's name: the people without what they are grouped by.
    fn without(self) -> &'static str {
        match self {
            PeopleGrouping::None => "",
            PeopleGrouping::Type => "No Type",
            PeopleGrouping::Gender => "No Gender",
            PeopleGrouping::Tag => "No Tag",
        }
    }
}

/// Some of the named people of a [`PeopleList`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeopleGroup {
    /// Its own among the groups of a list, the same from one list to the next: a tag's
    /// id, the type or the gender; empty for the people without one.
    pub key: String,
    /// "Actor", "Female", a tag's name, "No Type"; empty when nothing groups them.
    pub name: String,
    /// A tag's path, when it is in a folder.
    pub detail: Option<String>,
    /// Their places in [`PeopleShelf::people`], in its order.
    pub people: Vec<usize>,
}

/// The people that match a search, grouped.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PeopleList {
    /// The named people: one group when nothing groups them, else the groups by name,
    /// the people without one last. None is empty.
    pub groups: Vec<PeopleGroup>,
    /// The ones made from a group of faces and not named yet ([`Person::generated`]),
    /// in the most medias first, by place in [`PeopleShelf::people`].
    pub unnamed: Vec<usize>,
    /// How many people match, each counted once however many groups they are in.
    pub count: usize,
}

/// What a person is grouped under: a [`PeopleGroup`]'s key, name and detail.
#[derive(Debug, Clone)]
struct Heading {
    key: String,
    name: String,
    detail: Option<String>,
}

impl Heading {
    /// A value as written: the same one in other letters' case is the same group.
    fn value(value: &str) -> Option<Self> {
        let name = value.trim();
        (!name.is_empty()).then(|| Heading {
            key: fold(name),
            name: name.to_owned(),
            detail: None,
        })
    }
}

/// A person, with what the searches and groups read.
#[derive(Debug, Clone)]
struct Entry {
    /// Their name and other names, folded.
    names: Vec<String>,
    kind: Option<Heading>,
    gender: Option<Heading>,
    tags: Vec<Heading>,
    /// How many medias they are in.
    medias: u64,
}

/// The people of a library, as [`ServerCopy::people_shelf`] reads them.
#[derive(Debug, Clone, Default)]
pub struct PeopleShelf {
    people: Vec<Person>,
    entries: Vec<Entry>,
}

impl PeopleShelf {
    /// From the people of a library in the order they show, its tags, and how many
    /// medias each person is in (by id; none when missing).
    pub fn new(people: Vec<Person>, tags: Vec<Tag>, medias: &BTreeMap<String, u64>) -> Self {
        let names = Names::new(vec![], tags, vec![], vec![], vec![]);
        let entries = people
            .iter()
            .map(|person| Entry {
                names: std::iter::once(&person.name)
                    .chain(person.alt.iter().flatten())
                    .map(|name| fold(name))
                    .collect(),
                kind: (person.kind.as_ref())
                    .and_then(kind_label)
                    .and_then(|kind| Heading::value(&kind)),
                gender: person.gender.as_ref().and_then(gender_label),
                tags: details::person_tags(person, &names)
                    .into_iter()
                    .map(|chip| Heading {
                        key: chip.id,
                        name: chip.name,
                        detail: chip.detail,
                    })
                    .collect(),
                medias: medias.get(&person.id).copied().unwrap_or(0),
            })
            .collect();
        PeopleShelf { people, entries }
    }

    /// Every person of the library, by name.
    pub fn people(&self) -> &[Person] {
        &self.people
    }

    /// How many medias of the library the person at this place is in.
    pub fn medias(&self, place: usize) -> u64 {
        self.entries.get(place).map_or(0, |entry| entry.medias)
    }

    /// The people `search` finds in their name or one of their other names (without
    /// case or accents; all when blank), grouped.
    pub fn list(&self, search: &str, grouping: PeopleGrouping) -> PeopleList {
        let search = fold(search.trim());
        let found = (self.people.iter().zip(&self.entries).enumerate())
            .filter(|(_, (_, entry))| entry.names.iter().any(|name| name.contains(&search)));
        let mut list = PeopleList::default();
        // By name, then key: two tags may have the same name.
        let mut groups: BTreeMap<(String, String), PeopleGroup> = BTreeMap::new();
        let mut without = PeopleGroup {
            key: String::new(),
            name: grouping.without().to_owned(),
            detail: None,
            people: Vec::new(),
        };
        for (place, (person, entry)) in found {
            list.count += 1;
            if person.generated {
                list.unnamed.push(place);
                continue;
            }
            let headings: &[Heading] = match grouping {
                PeopleGrouping::None => &[],
                PeopleGrouping::Type => entry.kind.as_slice(),
                PeopleGrouping::Gender => entry.gender.as_slice(),
                PeopleGrouping::Tag => &entry.tags,
            };
            if headings.is_empty() {
                without.people.push(place);
            }
            for heading in headings {
                let group = groups
                    .entry((fold(&heading.name), heading.key.clone()))
                    .or_insert_with(|| PeopleGroup {
                        key: heading.key.clone(),
                        name: heading.name.clone(),
                        detail: heading.detail.clone(),
                        people: Vec::new(),
                    });
                // A tag listed twice.
                if group.people.last() != Some(&place) {
                    group.people.push(place);
                }
            }
        }
        list.groups = groups.into_values().collect();
        if !without.people.is_empty() {
            list.groups.push(without);
        }
        // Stable: as many medias, by name.
        (list.unnamed).sort_by_key(|place| Reverse(self.entries[*place].medias));
        list
    }
}

/// A person's gender as a group; none when not known.
fn gender_label(gender: &Gender) -> Option<Heading> {
    Heading::value(match gender {
        Gender::Female => "Female",
        Gender::Male => "Male",
        Gender::Animal => "Animal",
        Gender::Other => "Other",
        Gender::Custom(gender) => gender,
        Gender::Unknown => "",
    })
}

impl ServerCopy {
    /// The people of a library, ready to be searched and grouped, from the copy: their
    /// tags' names, and how many medias each is in.
    pub async fn people_shelf(&self, library: &str) -> Result<PeopleShelf> {
        let people = self.people(library).await?;
        let tags = self.tags(library).await?;
        let medias = self.mirror().people_media_counts(library).await?;
        Ok(PeopleShelf::new(people, tags, &medias))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::person::PersonType;

    fn person(id: &str, name: &str) -> Person {
        Person {
            id: id.into(),
            name: name.into(),
            ..Default::default()
        }
    }

    fn tag(id: &str, name: &str, path: &str) -> Tag {
        serde_json::from_value(serde_json::json!({"id": id, "name": name, "path": path,
            "modified": 1, "added": 1, "generated": false}))
        .unwrap()
    }

    fn shelf() -> PeopleShelf {
        let people = vec![
            Person {
                kind: Some(PersonType::Actor),
                gender: Some(Gender::Female),
                tags: Some(vec!["work".into(), "friends".into(), "work".into()]),
                ..person("alice", "Alice")
            },
            Person {
                kind: Some(PersonType::from("actor".to_owned())),
                gender: Some(Gender::Unknown),
                alt: Some(vec!["Élodie".into()]),
                ..person("bob", "Bob")
            },
            Person {
                gender: Some(Gender::Custom(" ".into())),
                tags: Some(vec!["friends".into()]),
                ..person("carol", "Carol")
            },
            Person {
                generated: true,
                kind: Some(PersonType::Family),
                ..person("f1", "Face 1")
            },
            Person {
                generated: true,
                ..person("f2", "Face 2")
            },
            Person {
                generated: true,
                ..person("f3", "Face 3")
            },
        ];
        let tags = vec![tag("work", "Work", "/"), tag("friends", "Friends", "/life")];
        let medias = [("f1", 2), ("f2", 9), ("alice", 4)].map(|(id, n)| (id.to_owned(), n));
        PeopleShelf::new(people, tags, &medias.into())
    }

    /// The groups' names, with their people's ids.
    fn groups(shelf: &PeopleShelf, list: &PeopleList) -> Vec<(String, Vec<String>)> {
        let id = |place: &usize| shelf.people()[*place].id.clone();
        (list.groups.iter())
            .map(|group| (group.name.clone(), group.people.iter().map(id).collect()))
            .collect()
    }

    fn expected(groups: &[(&str, &[&str])]) -> Vec<(String, Vec<String>)> {
        (groups.iter())
            .map(|(name, ids)| {
                let ids = ids.iter().map(|id| (*id).to_owned()).collect();
                ((*name).to_owned(), ids)
            })
            .collect()
    }

    #[test]
    fn the_named_people_group_by_type_gender_or_tag() {
        let shelf = shelf();
        let by = |grouping| groups(&shelf, &shelf.list("", grouping));
        assert_eq!(
            by(PeopleGrouping::None),
            expected(&[("", &["alice", "bob", "carol"])])
        );
        // The same type written otherwise is the same group; those without one last.
        assert_eq!(
            by(PeopleGrouping::Type),
            expected(&[("Actor", &["alice", "bob"]), ("No Type", &["carol"])])
        );
        // Not known, or blank: none.
        assert_eq!(
            by(PeopleGrouping::Gender),
            expected(&[("Female", &["alice"]), ("No Gender", &["bob", "carol"])])
        );
        // Under each of their tags, once.
        assert_eq!(
            by(PeopleGrouping::Tag),
            expected(&[
                ("Friends", &["alice", "carol"]),
                ("Work", &["alice"]),
                ("No Tag", &["bob"]),
            ])
        );
        let list = shelf.list("", PeopleGrouping::Tag);
        assert_eq!(list.groups[0].key, "friends");
        assert_eq!(list.groups[0].detail.as_deref(), Some("/life"));
        assert_eq!(list.count, 6, "each counted once");
    }

    #[test]
    fn those_not_named_yet_come_by_how_many_medias_they_are_in() {
        let shelf = shelf();
        for grouping in PeopleGrouping::ALL {
            let list = shelf.list("", grouping);
            let ids: Vec<&str> = (list.unnamed.iter())
                .map(|place| shelf.people()[*place].id.as_str())
                .collect();
            assert_eq!(ids, ["f2", "f1", "f3"]);
        }
        assert_eq!(shelf.medias(4), 9);
        assert_eq!(shelf.medias(5), 0);
    }

    #[test]
    fn a_search_reads_every_name_and_leaves_no_empty_group() {
        let shelf = shelf();
        let list = shelf.list(" elod", PeopleGrouping::Gender);
        assert_eq!(groups(&shelf, &list), expected(&[("No Gender", &["bob"])]));
        assert_eq!((list.count, list.unnamed.len()), (1, 0));
        let list = shelf.list("ALI", PeopleGrouping::Type);
        assert_eq!(groups(&shelf, &list), expected(&[("Actor", &["alice"])]));
        assert_eq!(
            shelf.list("nobody", PeopleGrouping::Tag),
            PeopleList::default()
        );
    }
}
