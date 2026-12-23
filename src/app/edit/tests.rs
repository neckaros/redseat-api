use serde_json::json;

use super::{
    MovieForm, SerieForm, TagForm, movie_status_choices, serie_status_choices, serie_type_choices,
    tag_parent_choices,
};
use crate::types::movie::{Movie, MovieStatus};
use crate::types::other_ids::OtherIds;
use crate::types::serie::{Serie, SerieStatus, SerieType};
use crate::types::tag::Tag;

fn tag(id: &str, parent: Option<&str>) -> Tag {
    serde_json::from_value(json!({
        "id": id,
        "name": id,
        "parent": parent,
        "alt": ["Kitty", " kitty ", "Felid"],
        "otherids": ["wiki:1", "wiki:2"],
        "modified": 1,
        "added": 1,
        "generated": false,
        "path": "/",
    }))
    .unwrap()
}

#[test]
fn a_movie_s_form_changes_only_what_differs() {
    let movie = Movie {
        id: "m".into(),
        name: "Metropolis".into(),
        kind: Some(json!("feature")),
        status: Some(MovieStatus::Released),
        year: Some(1927),
        overview: Some("A city.".into()),
        airdate: Some(-1_356_998_400_000),
        duration: Some(153),
        imdb_rating: Some(8.3),
        imdb_votes: Some(190_000),
        tmdb: Some(19),
        ..Default::default()
    };
    let form = MovieForm::new(&movie);
    assert_eq!(
        (form.year.as_str(), form.kind.as_str()),
        ("1927", "feature")
    );
    assert_eq!(form.imdb_rating, "8.3");
    assert!(form.change(&movie).is_empty(), "nothing typed");
    assert_eq!(form.problem(), None);

    let typed = MovieForm {
        name: " Metropolis, restored ".into(),
        status: Some(MovieStatus::Planned),
        overview: String::new(),
        lang: "de".into(),
        duration: "149".into(),
        imdb_rating: "8,4".into(),
        digitalairdate: Some(86_400_000),
        trakt: "12".into(),
        ..form.clone()
    };
    assert_eq!(typed.problem(), None);
    let change = typed.change(&movie);
    assert_eq!(change.name.as_deref(), Some("Metropolis, restored"));
    assert_eq!(change.status, Some(MovieStatus::Planned));
    assert_eq!(change.overview.as_deref(), Some(""), "a text is emptied");
    assert_eq!(change.lang.as_deref(), Some("de"));
    assert_eq!(change.duration, Some(149));
    assert_eq!(change.imdb_rating, Some(8.4));
    assert_eq!(change.digitalairdate, Some(86_400_000));
    assert_eq!(change.trakt, Some(12));
    assert_eq!(
        (change.year, change.airdate, change.tmdb),
        (None, None, None)
    );

    // What the server cannot clear, emptied, changes nothing.
    let emptied = MovieForm {
        name: " ".into(),
        kind: String::new(),
        status: None,
        year: String::new(),
        airdate: None,
        duration: String::new(),
        imdb_rating: String::new(),
        tmdb: String::new(),
        ..form.clone()
    };
    assert_eq!(emptied.problem(), None);
    assert!(emptied.change(&movie).is_empty());

    // A number that does not read says so, and changes nothing.
    let wrong = |form: MovieForm| (form.problem().is_some(), form.change(&movie).is_empty());
    for year in ["19x7", "-3", "70000", "19.5"] {
        let year = year.to_owned();
        assert_eq!(
            wrong(MovieForm {
                year,
                ..form.clone()
            }),
            (true, true)
        );
    }
    for imdb_rating in ["11", "-1", "NaN", "high"] {
        let imdb_rating = imdb_rating.to_owned();
        let form = MovieForm {
            imdb_rating,
            ..form.clone()
        };
        assert_eq!(wrong(form), (true, true));
    }
}

#[test]
fn a_show_s_form_replaces_its_lists_whole() {
    let serie = Serie {
        id: "s".into(),
        name: "Signals".into(),
        alt: Some(vec!["Signaux".into()]),
        otherids: Some(OtherIds(vec!["guide:4".into()])),
        kind: Some(SerieType::Tv),
        status: Some(SerieStatus::Returning),
        tvdb: Some(7),
        ..Default::default()
    };
    let form = SerieForm::new(&serie);
    assert!(form.change(&serie).is_empty(), "nothing typed");

    let typed = SerieForm {
        alt: vec![
            "Signaux".into(),
            " Segnali ".into(),
            "Segnali".into(),
            "".into(),
        ],
        otherids: Vec::new(),
        status: Some(SerieStatus::Ended),
        trailer: "https://video.example/1".into(),
        tvdb: "8".into(),
        ..form.clone()
    };
    let change = typed.change(&serie);
    let names = vec!["Signaux".to_owned(), "Segnali".to_owned()];
    assert_eq!(change.alt, Some(names), "trimmed, each once");
    assert_eq!(change.otherids, Some(OtherIds(Vec::new())));
    assert_eq!(change.status, Some(SerieStatus::Ended));
    assert_eq!(change.trailer.as_deref(), Some("https://video.example/1"));
    assert_eq!(change.tvdb, Some(8));
    assert_eq!((change.name, change.kind, change.year), (None, None, None));

    let wrong = SerieForm {
        tvdb: "eight".into(),
        ..form
    };
    assert_eq!(
        wrong.problem(),
        Some("The TVDB ID is a number, like 81189.")
    );
}

#[test]
fn a_tag_s_form_adds_and_removes_names_and_ids() {
    let cat = tag("cat", Some("animals"));
    let mut form = TagForm::new(&cat);
    assert_eq!(form.alt, ["Kitty", "Felid"], "each shown once");
    assert!(form.change(&cat).is_empty(), "nothing typed");

    form.parent = None;
    form.alt = vec!["Felid".into(), " Puss ".into()];
    form.otherids = vec!["wiki:2".into(), "wiki:3".into()];
    let change = form.change(&cat);
    assert_eq!(change.name, None);
    assert_eq!(change.parent.as_deref(), Some(""), "to the root");
    assert_eq!(change.add_alts, Some(vec!["Puss".to_owned()]));
    let stored = vec!["Kitty".to_owned(), " kitty ".to_owned()];
    assert_eq!(change.remove_alts, Some(stored), "as stored");
    assert_eq!(change.add_otherids, Some(vec!["wiki:3".to_owned()]));
    assert_eq!(change.remove_otherids, Some(vec!["wiki:1".to_owned()]));
}

#[test]
fn a_tag_goes_under_any_tag_outside_its_own() {
    let tags = [
        tag("animals", None),
        tag("cat", Some("animals")),
        tag("lion", Some("cat")),
        tag("cub", Some("lion")),
        tag("places", None),
    ];
    let ids = |tag: &str| -> Vec<String> {
        (tag_parent_choices(tag, &tags).into_iter())
            .map(|tag| tag.id.clone())
            .collect()
    };
    assert_eq!(ids("cat"), ["animals", "places"]);
    assert_eq!(ids("cub"), ["animals", "cat", "lion", "places"]);
}

#[test]
fn the_statuses_are_those_the_server_knows() {
    let movies = movie_status_choices();
    assert_eq!(movies.len(), 8);
    assert_eq!(movies[1].label, "In production");
    let series = serie_status_choices();
    assert_eq!(series.len(), 10);
    assert_eq!(series[0].label, "Returning series");
    assert_eq!(series[9].label, "Unknown");
}

#[test]
fn a_show_s_types_are_the_server_s_and_its_own() {
    let types = serie_type_choices(None);
    assert_eq!(types.len(), 20);
    assert_eq!(types[0].label, "TV");
    for choice in &types {
        let read = SerieType::from_string(&choice.value.to_string());
        assert_eq!(read, choice.value, "one the server knows");
        assert!(!matches!(read, SerieType::Custom(_)));
    }
    assert_eq!(serie_type_choices(Some(&SerieType::Ova)), types);
    // A plugin's own is kept, as it wrote it.
    let own = SerieType::Custom("Web series".into());
    let types = serie_type_choices(Some(&own));
    assert_eq!(types.len(), 21);
    assert_eq!(
        (&types[20].value, types[20].label.as_str()),
        (&own, "Web series")
    );
}
