use super::*;
use crate::types::other_ids::OtherIds;

/// What changes would show: the label, the value now, the one suggested.
fn shown(changes: &[FieldChange]) -> Vec<(&str, &str, &str, FieldEffect)> {
    (changes.iter())
        .map(|c| {
            (
                c.label.as_str(),
                c.current.as_str(),
                c.suggested.as_str(),
                c.effect,
            )
        })
        .collect()
}

fn fields(changes: &[FieldChange]) -> Vec<FormField> {
    changes.iter().map(|change| change.field).collect()
}

fn found_movie() -> Movie {
    Movie {
        id: "tmdb:1".into(),
        name: "Film".into(),
        status: Some(MovieStatus::Released),
        year: Some(2019),
        overview: Some("  ".into()),
        lang: Some("fr".into()),
        airdate: Some(1_552_003_200_000),
        duration: Some(125),
        imdb: Some("tt1".into()),
        tmdb: Some(1),
        ..Default::default()
    }
}

#[test]
fn a_movie_found_suggests_what_differs() {
    use FieldEffect::{Add, Modify};
    let form = MovieForm {
        name: "Film ".into(),
        year: "2018".into(),
        lang: "fr".into(),
        overview: "Mine.".into(),
        ..Default::default()
    };
    let changes = form.changes(&found_movie());
    assert_eq!(
        shown(&changes),
        [
            ("Status", "Not set", "Released", Add),
            ("Year", "2018", "2019", Modify),
            ("Release date", "Not set", "Mar 8, 2019", Add),
            ("Runtime (minutes)", "Not set", "125", Add),
            ("IMDb ID", "Not set", "tt1", Add),
            ("TMDB ID", "Not set", "1", Add),
        ],
        "not the same name and language, nor the blank overview"
    );

    // One taken: the others stay, and are still suggested.
    let mut one = form.clone();
    one.apply(&found_movie(), &[FormField::Year]);
    assert_eq!(
        one,
        MovieForm {
            year: "2019".into(),
            ..form.clone()
        }
    );
    assert_eq!(one.changes(&found_movie()).len(), changes.len() - 1);

    // All taken: nothing more to suggest, and what it says nothing of stays.
    let mut all = form;
    all.apply(&found_movie(), &fields(&changes));
    assert_eq!(all.changes(&found_movie()), []);
    assert_eq!(all.overview, "Mine.");
    all.apply(&found_movie(), &[FormField::Overview]);
    assert_eq!(all.overview, "Mine.", "a field with nothing to say");
}

#[test]
fn a_new_movie_s_form_is_filled_whole() {
    let mut form = MovieForm::default();
    let changes = form.changes(&found_movie());
    assert!(changes.iter().all(|c| c.effect == FieldEffect::Add));
    form.apply(&found_movie(), &fields(&changes));
    let mut expected = MovieForm::new(&found_movie());
    expected.overview = String::new();
    assert_eq!(form, expected);
}

#[test]
fn a_show_s_lists_are_added_to() {
    let form = SerieForm {
        name: "Show".into(),
        alt: vec!["Mine".into(), "Le Show".into()],
        otherids: vec!["wiki:1".into()],
        ..Default::default()
    };
    let found = Serie {
        id: "anilist:33".into(),
        name: "Show".into(),
        alt: Some(vec!["le show".into(), "Die Show".into()]),
        kind: Some(SerieType::TvShort),
        status: Some(SerieStatus::Unknown),
        ..Default::default()
    };
    let changes = form.changes(&found);
    assert_eq!(
        shown(&changes),
        [
            (
                "Other names",
                "Mine\nLe Show",
                "Mine\nLe Show\nDie Show",
                FieldEffect::Modify
            ),
            ("Type", "Not set", "TV short", FieldEffect::Add),
            (
                "Other IDs",
                "wiki:1",
                "wiki:1\nanilist:33",
                FieldEffect::Modify
            ),
        ],
        "its source's id is kept, an unknown status is nothing"
    );
    let mut form = form;
    form.apply(&found, &fields(&changes));
    assert_eq!(form.alt, ["Mine", "Le Show", "Die Show"]);
    assert_eq!(form.otherids, ["wiki:1", "anilist:33"]);
    assert_eq!(form.changes(&found), []);
}

#[test]
fn an_id_a_field_holds_is_not_among_the_others() {
    let found = Serie {
        id: "tmdb:7".into(),
        name: "Show".into(),
        tmdb: Some(7),
        ..Default::default()
    };
    let changes = SerieForm::default().changes(&found);
    assert_eq!(fields(&changes), [FormField::Name, FormField::Tmdb]);
}

#[test]
fn a_book_and_a_person_follow_the_same_rule() {
    let form = BookForm {
        name: "Book".into(),
        kind: Some(BookType::Manga),
        ..Default::default()
    };
    let found = Book {
        id: "x".into(),
        name: "Book".into(),
        kind: Some(BookType::Book),
        volume: Some(3.5),
        isbn13: Some("9780000000001".into()),
        ..Default::default()
    };
    assert_eq!(
        shown(&form.changes(&found)),
        [
            ("Type", "Manga", "Book", FieldEffect::Modify),
            ("Volume", "Not set", "3.5", FieldEffect::Add),
            ("ISBN-13", "Not set", "9780000000001", FieldEffect::Add),
        ]
    );

    let mut form = PersonForm {
        name: "Ada".into(),
        otherids: vec!["wiki:1".into()],
        ..Default::default()
    };
    let found = Person {
        id: "local".into(),
        name: "Ada".into(),
        kind: Some(PersonType::Author),
        gender: Some(Gender::Female),
        birthday: Some(0),
        otherids: Some(OtherIds(vec!["wiki:1".into()])),
        ..Default::default()
    };
    let changes = form.changes(&found);
    assert_eq!(
        shown(&changes),
        [
            ("Type", "Not set", "Author", FieldEffect::Add),
            ("Gender", "Not set", "Female", FieldEffect::Add),
        ],
        "a date of 0 is none"
    );
    form.apply(&found, &fields(&changes));
    assert_eq!(form.kind, Some(PersonType::Author));
    assert_eq!(form.gender, Some(Gender::Female));
}

/// A type or a status a source gives blank says nothing: the user's stays.
#[test]
fn a_blank_type_changes_nothing() {
    let book = BookForm {
        kind: Some(BookType::Manga),
        ..Default::default()
    };
    let serie = SerieForm {
        kind: Some(SerieType::Anime),
        status: Some(SerieStatus::Ended),
        ..Default::default()
    };
    for blank in ["", "  "] {
        let found = Book {
            kind: Some(BookType::Custom(blank.into())),
            ..Default::default()
        };
        assert_eq!(book.changes(&found), []);
        let mut applied = book.clone();
        applied.apply(&found, &[FormField::Kind]);
        assert_eq!(applied, book);
        let found = Serie {
            kind: Some(SerieType::Custom(blank.into())),
            status: Some(SerieStatus::Other(blank.into())),
            ..Default::default()
        };
        assert_eq!(serie.changes(&found), []);
    }
    let found = Book {
        kind: Some(BookType::Book),
        ..Default::default()
    };
    assert_eq!(book.changes(&found)[0].suggested, "Book");
}

/// The own id of an item found goes in its source's field, whatever name its source has
/// there, and with the other ids only when there is none.
#[test]
fn the_id_of_an_item_found_goes_in_its_field() {
    let suggested = |serie: Serie| {
        let changes = SerieForm::default().changes(&serie);
        (changes.into_iter())
            .map(|change| (change.field, change.suggested))
            .collect::<Vec<_>>()
    };
    let serie = |id: &str, imdb: Option<&str>| Serie {
        id: id.into(),
        imdb: imdb.map(str::to_owned),
        ..Default::default()
    };
    let imdb = [(FormField::Imdb, "tt1".to_owned())];
    assert_eq!(suggested(serie("IMDB:tt1", Some("tt1"))), imdb);
    assert_eq!(suggested(serie("imdb:tt1", None)), imdb);
    assert_eq!(
        suggested(serie("tvmaze:7", None)),
        [(FormField::OtherIds, "tvmaze:7".to_owned())]
    );
    assert_eq!(suggested(serie("a1b2", None)), [], "the library's own");
    let book = Book {
        id: "openlibrary_work_id:OL1W".into(),
        ..Default::default()
    };
    let changes = BookForm::default().changes(&book);
    assert_eq!(fields(&changes), [FormField::OpenLibraryWork]);
}
