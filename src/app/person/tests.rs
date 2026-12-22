//! A person's page, on items built here.

use super::{
    PersonForm, PersonWorks, book_credits, credit_role, life_line, person_page, title_credits,
};
use crate::app::books::Bookshelf;
use crate::app::catalog::Catalog;
use crate::app::details::Names;
use crate::mirror::FileLinks;
use crate::types::book::Book;
use crate::types::media::MediaItemReference;
use crate::types::movie::Movie;
use crate::types::person::{Person, PersonType, PersonWithRoles};
use crate::types::{ItemWithRelations, Relations};
use rs_plugin_common_interfaces::url::RsLink;

/// Midnight UTC of a day, in Unix ms.
fn day(year: i32, month: u8, day: u8) -> i64 {
    let month = time::Month::try_from(month).unwrap();
    let date = time::Date::from_calendar_date(year, month, day).unwrap();
    date.midnight().assume_utc().unix_timestamp() * 1000
}

fn alice() -> Person {
    Person {
        id: "alice".into(),
        name: "Alice".into(),
        ..Default::default()
    }
}

fn link(platform: &str, id: &str) -> RsLink {
    RsLink {
        platform: platform.into(),
        id: id.into(),
        ..Default::default()
    }
}

fn credit(person: &str, roles: &[PersonType], characters: &[&str]) -> PersonWithRoles {
    PersonWithRoles {
        person: Person {
            id: person.into(),
            ..Default::default()
        },
        roles: (!roles.is_empty()).then(|| roles.to_vec()),
        characters: (!characters.is_empty())
            .then(|| characters.iter().map(|c| (*c).to_owned()).collect()),
        ..Default::default()
    }
}

fn reference(id: &str) -> MediaItemReference {
    MediaItemReference {
        id: id.into(),
        conf: None,
        model: None,
    }
}

fn credited<T>(item: T, people: &[&str], details: Vec<PersonWithRoles>) -> ItemWithRelations<T> {
    ItemWithRelations {
        item,
        relations: Some(Relations {
            people: Some(people.iter().map(|id| reference(id)).collect()),
            people_details: (!details.is_empty()).then_some(details),
            ..Default::default()
        }),
    }
}

#[test]
fn says_when_a_person_lived() {
    let born = day(1980, 3, 12);
    let line = |now| life_line(Some(born), None, now);
    assert_eq!(
        line(day(2025, 3, 11)).as_deref(),
        Some("Born Mar 12, 1980 · 44")
    );
    assert_eq!(
        line(day(2025, 3, 12)).as_deref(),
        Some("Born Mar 12, 1980 · 45")
    );
    let (born, died) = (day(1920, 3, 12), day(1990, 5, 3));
    assert_eq!(
        life_line(Some(born), Some(died), 0).as_deref(),
        Some("Mar 12, 1920 – May 3, 1990 · aged 70")
    );
    assert_eq!(
        life_line(None, Some(died), 0).as_deref(),
        Some("Died May 3, 1990")
    );
    // No date, or 0: how the phone app clears one.
    assert_eq!(life_line(None, None, 0), None);
    assert_eq!(life_line(Some(0), Some(0), 0), None);
}

#[test]
fn a_page_shows_names_type_country_bio_and_links() {
    let person = Person {
        name: " Alice ".into(),
        alt: Some(vec![
            "alice".into(),
            "Al".into(),
            " al ".into(),
            String::new(),
            "Ally".into(),
        ]),
        kind: Some(PersonType::Custom("Family friend".into())),
        country: Some(" FR ".into()),
        bio: Some("An actress.\n\nBorn in Paris.".into()),
        socials: Some(vec![
            link("instagram", "alice"),
            link("link", "https://www.example.com/alice"),
            link("link", "not a url"),
        ]),
        ..alice()
    };
    let page = person_page(
        person,
        PersonWorks::Titles(Vec::new()),
        &Names::default(),
        0,
    );
    assert_eq!(page.name, "Alice");
    assert_eq!(page.aka, ["Al", "Ally"], "each once, without the name");
    assert_eq!(page.kind.as_deref(), Some("Family friend"));
    assert_eq!(page.country.as_deref(), Some("FR"));
    assert_eq!(page.bio, ["An actress.", "Born in Paris."]);
    let socials: Vec<(&str, Option<&str>)> = (page.socials.iter())
        .map(|s| (s.label.as_str(), s.url.as_deref()))
        .collect();
    assert_eq!(
        socials,
        [
            ("instagram", None),
            ("example.com", Some("https://www.example.com/alice")),
            ("not a url", None),
        ]
    );
    assert_eq!(page.socials[0].link, link("instagram", "alice"));

    let actor = Person {
        kind: Some(PersonType::Actor),
        ..alice()
    };
    let page = person_page(actor, PersonWorks::Titles(Vec::new()), &Names::default(), 0);
    assert_eq!(page.kind.as_deref(), Some("Actor"));
    assert!(page.aka.is_empty() && page.bio.is_empty() && page.socials.is_empty());
    assert_eq!((page.life, page.country), (None, None));
}

#[test]
fn a_credit_says_the_roles_then_the_characters() {
    let role = |roles: &[PersonType], characters: &[&str]| {
        credit_role(&credit("alice", roles, characters))
    };
    assert_eq!(
        role(&[PersonType::Actor], &["Tyler Durden"]).as_deref(),
        Some("Actor · as Tyler Durden")
    );
    assert_eq!(
        role(&[PersonType::Director, PersonType::Writer], &[]).as_deref(),
        Some("Director, Writer")
    );
    assert_eq!(role(&[], &["Marla"]).as_deref(), Some("as Marla"));
    assert_eq!(role(&[], &[]), None);
}

#[test]
fn a_movies_library_shows_their_titles_with_their_role() {
    let movie = |id: &str, year: u16| Movie {
        id: id.into(),
        name: format!("Movie {id}"),
        year: Some(year),
        ..Default::default()
    };
    let movies = vec![
        credited(
            movie("fight", 1999),
            &[],
            vec![credit("alice", &[PersonType::Actor], &["Tyler Durden"])],
        ),
        // Named without details.
        credited(movie("seven", 2005), &["alice"], Vec::new()),
        credited(
            movie("other", 2010),
            &["bob"],
            vec![credit("bob", &[PersonType::Director], &[])],
        ),
    ];
    let catalog = Catalog::movies(movies, &[], FileLinks::default(), 0);
    let credits = title_credits(&catalog, "alice");
    let titles: Vec<(&str, Option<&str>)> = (credits.iter())
        .map(|c| (c.tile.title.id.as_str(), c.role.as_deref()))
        .collect();
    assert_eq!(
        titles,
        [("seven", None), ("fight", Some("Actor · as Tyler Durden"))],
        "the latest released first"
    );
    assert_eq!(credits[1].tile.subtitle, "1999");
}

#[test]
fn a_books_library_shows_the_books_they_wrote_or_are_in() {
    let book = |id: &str, year: u16| Book {
        id: id.into(),
        name: format!("Book {id}"),
        year: Some(year),
        ..Default::default()
    };
    let books = vec![
        credited(book("written", 2001), &["alice"], Vec::new()),
        credited(
            book("about", 2010),
            &["bob", "alice"],
            vec![credit("alice", &[PersonType::Character], &[])],
        ),
        credited(book("other", 2020), &["bob"], Vec::new()),
    ];
    let people = vec![
        alice(),
        Person {
            id: "bob".into(),
            name: "Bob".into(),
            ..Default::default()
        },
    ];
    let shelf = Bookshelf::new(books, &[], people, Vec::new(), &FileLinks::default());
    let credits = book_credits(&shelf, "alice");
    let found: Vec<(&str, &str, &str)> = (credits.iter())
        .map(|c| {
            let tile = &c.tile;
            (
                tile.book.id.as_str(),
                c.role.as_str(),
                tile.subtitle.as_str(),
            )
        })
        .collect();
    assert_eq!(
        found,
        [
            ("about", "Character", "Bob"),
            ("written", "Author", "Alice")
        ]
    );
    assert!(book_credits(&shelf, "nobody").is_empty());
}

#[test]
fn a_photos_page_keeps_the_count_and_the_newest() {
    let page = person_page(
        alice(),
        PersonWorks::Photos {
            count: 120,
            recent: Vec::new(),
        },
        &Names::default(),
        0,
    );
    assert_eq!(
        page.works,
        PersonWorks::Photos {
            count: 120,
            recent: Vec::new()
        }
    );
}

#[test]
fn a_form_changes_what_differs() {
    let person = Person {
        alt: Some(vec!["Al".into(), "Ally".into()]),
        bio: Some("Before".into()),
        birthday: Some(day(1980, 3, 12)),
        country: Some("FR".into()),
        ..alice()
    };
    let mut form = PersonForm::new(&person);
    assert!(form.change(&person).is_empty(), "nothing typed");

    form.name = " Alicia ".into();
    form.aka = vec!["Al".into(), "Lissa".into()];
    form.bio = String::new();
    form.birthday = None;
    form.kind = Some(PersonType::Actor);
    let change = form.change(&person);
    assert_eq!(change.name.as_deref(), Some("Alicia"));
    assert_eq!(change.add_alts, Some(vec!["Lissa".to_owned()]));
    assert_eq!(change.remove_alts, Some(vec!["Ally".to_owned()]));
    assert_eq!(change.bio.as_deref(), Some(""), "cleared");
    assert_eq!(change.birthday, Some(0), "cleared as the phone app does");
    assert_eq!(change.kind, Some(PersonType::Actor));
    assert_eq!((change.country, change.death), (None, None));

    // An emptied name changes nothing.
    form.name = "  ".into();
    assert_eq!(form.change(&person).name, None);

    // Their ids in the metadata sources.
    let mut form = PersonForm {
        imdb: "nm1".into(),
        slug: "alice".into(),
        tmdb: "31".into(),
        trakt: "x".into(),
        otherids: vec!["guide:9".into()],
        ..PersonForm::new(&person)
    };
    assert_eq!(form.problem(), Some("The Trakt ID is a number, like 481."));
    form.trakt = "32".into();
    assert_eq!(form.problem(), None);
    let expected = crate::mirror::PersonChange {
        imdb: Some("nm1".into()),
        slug: Some("alice".into()),
        tmdb: Some(31),
        trakt: Some(32),
        otherids: Some(vec!["guide:9".to_owned()].into()),
        ..Default::default()
    };
    assert_eq!(form.change(&person), expected);
}

#[test]
fn a_form_removes_a_name_as_each_of_its_stored_forms() {
    let person = Person {
        alt: Some(vec![" Al ".into(), "al".into(), "Ally".into()]),
        ..alice()
    };
    let mut form = PersonForm::new(&person);
    assert_eq!(form.aka, ["Al", "Ally"], "shown once");
    form.aka = vec!["Ally".into()];
    let change = form.change(&person);
    assert_eq!(
        change.remove_alts,
        Some(vec![" Al ".to_owned(), "al".to_owned()])
    );
    assert_eq!(change.add_alts, None);

    // Typed again in another case: the one stored that way stays.
    form.aka = vec!["al".into(), "Ally".into()];
    let change = form.change(&person);
    assert_eq!(change.remove_alts, Some(vec![" Al ".to_owned()]));
    assert_eq!(change.add_alts, Some(vec!["al".to_owned()]));
}
