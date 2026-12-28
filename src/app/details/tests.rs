use super::*;
use crate::types::Relations;
use crate::types::media::{FileEpisode, MediaItemReference};

fn reference(id: &str, conf: Option<u16>) -> MediaItemReference {
    MediaItemReference {
        id: id.into(),
        conf,
        model: None,
    }
}

/// A model's score.
fn scored(id: &str, conf: u16) -> MediaItemReference {
    MediaItemReference {
        model: Some("wd-v3".into()),
        ..reference(id, Some(conf))
    }
}

fn tag(id: &str, name: &str, path: &str, generated: bool) -> Tag {
    serde_json::from_value(serde_json::json!({
        "id": id, "name": name, "parent": null, "alt": null, "modified": 0, "added": 0,
        "generated": generated, "path": path
    }))
    .unwrap()
}

fn person(id: &str, name: &str) -> Person {
    Person {
        id: id.into(),
        name: name.into(),
        ..Default::default()
    }
}

fn names() -> Names {
    Names::new(
        vec![
            person("p2", "Élodie"),
            person("p1", "Alice"),
            person("p3", "Bob Alison"),
        ],
        vec![
            tag("t1", "beach", "/", false),
            tag("t2", "cat", "/animals", false),
            tag("t3", "sunset", "/", true),
            tag("t4", "summer", "/", false),
            tag("t5", "alpine", "/", true),
        ],
        vec![Serie {
            id: "s1".into(),
            name: "Alps trip".into(),
            ..Default::default()
        }],
        vec![Movie {
            id: "f1".into(),
            name: "Alien".into(),
            ..Default::default()
        }],
        vec![Book {
            id: "b1".into(),
            name: "Alice in Wonderland".into(),
            ..Default::default()
        }],
    )
}

fn photo() -> MediaItem {
    MediaItem {
        item: Media {
            id: "m".into(),
            name: "IMG_0001.jpg".into(),
            description: Some("  ".into()),
            kind: FileType::Photo,
            mimetype: "image/jpeg".into(),
            size: Some(3_500_000),
            created: Some(1_700_000_000_000),
            added: Some(1_700_000_100_000),
            rating: Some(8.),
            width: Some(4032),
            height: Some(3024),
            model: Some("iPhone 15".into()),
            focal: Some(26),
            f_number: Some(1.8),
            sspeed: Some("1/120".into()),
            iso: Some(100),
            icc: Some("Display P3".into()),
            uploader: Some("u1".into()),
            lat: Some(48.8566),
            long: Some(2.3522),
            original_id: Some("orig".into()),
            origin: Some(RsLink {
                platform: "link".into(),
                id: "https://www.example.com/p/1".into(),
                ..Default::default()
            }),
            ..Default::default()
        },
        relations: Some(Relations {
            people: Some(vec![reference("p1", None), reference("gone", None)]),
            tags: Some(vec![
                reference("t1", None),
                scored("t2", 85),
                scored("t4", 100),
                scored("t3", 60),
                scored("t5", 90),
            ]),
            series: Some(vec![
                FileEpisode {
                    id: "s1".into(),
                    season: Some(1),
                    episode: Some(2),
                    episode_to: None,
                },
                FileEpisode {
                    id: "s1".into(),
                    season: Some(3),
                    episode: None,
                    episode_to: None,
                },
            ]),
            movies: Some(vec!["f1".into()]),
            books: Some(vec!["unknown-book".into()]),
            ..Default::default()
        }),
    }
}

#[test]
fn a_photo_shows_its_rows_dates_place_and_origin() {
    let details = MediaDetails::new(&photo(), &names());
    assert_eq!(details.name, "IMG_0001.jpg");
    assert_eq!(details.description, None, "blank");
    assert_eq!(details.rating, Some(8));
    let dates: Vec<(&str, i64)> = details.dates.iter().map(|d| (d.label, d.ms)).collect();
    assert_eq!(
        dates,
        [("Taken", 1_700_000_000_000), ("Added", 1_700_000_100_000)]
    );
    assert_eq!(details.dates[0].kind, DateKind::Taken);
    let rows: Vec<(&str, &str)> = (details.info.iter())
        .map(|d| (d.label, d.value.as_str()))
        .collect();
    assert_eq!(
        rows,
        [
            ("Type", "image/jpeg"),
            ("Size", "3.3 MB"),
            ("Dimensions", "4032 × 3024 (12 MP)"),
            ("Camera", "iPhone 15"),
            ("Exposure", "26 mm · ƒ/1.8 · 1/120 s · ISO 100"),
            ("Color profile", "Display P3"),
            ("Uploader", "u1"),
        ]
    );
    let place = details.place.unwrap();
    assert_eq!(place.label, "48.85660, 2.35220");
    assert_eq!(
        place.map_url,
        "https://www.openstreetmap.org/?mlat=48.856600&mlon=2.352200#map=15/48.856600/2.352200"
    );
    assert_eq!(
        details.origin,
        Some(Origin {
            label: "example.com".into(),
            url: Some("https://www.example.com/p/1".into()),
            account: None,
        })
    );
    assert_eq!(details.original.as_deref(), Some("orig"));
    assert_eq!(details.pages, None);
}

#[test]
fn relations_show_as_chips_with_their_names() {
    let details = MediaDetails::new(&photo(), &names());
    let people: Vec<&str> = details.people.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(people, ["Alice", "gone"], "an unknown name shows the id");
    let series: Vec<(Option<&str>, Option<u32>)> = (details.series.iter())
        .map(|c| (c.detail.as_deref(), c.season))
        .collect();
    assert_eq!(
        series,
        [(Some("S1 · E2"), Some(1)), (Some("Season 3"), Some(3))]
    );
    assert_eq!(details.series[0].name, "Alps trip");
    assert_eq!(details.movie.as_ref().unwrap().name, "Alien");
    assert_eq!(details.book.as_ref().unwrap().name, "unknown-book");

    // By confidence (none as above 100), then name; generated ones apart. A model's
    // score is to validate, 100 % included, and names the model.
    let tags: Vec<(&str, Option<&str>, bool)> = (details.tags.iter())
        .map(|t| {
            (
                t.chip.name.as_str(),
                t.chip.detail.as_deref(),
                t.to_validate,
            )
        })
        .collect();
    assert_eq!(
        tags,
        [
            ("beach", None, false),
            ("summer", Some("100% · wd-v3"), true),
            ("cat", Some("85% · wd-v3 · /animals"), true),
        ]
    );
    assert_eq!(details.tags[2].model.as_deref(), Some("wd-v3"));
    let generated: Vec<&str> = (details.generated_tags.iter())
        .map(|t| t.chip.name.as_str())
        .collect();
    assert_eq!(generated, ["alpine", "sunset"]);
    assert!(details.generated_tags.iter().all(|t| t.generated));
}

#[test]
fn a_score_without_a_model_is_a_persons() {
    let mut media = photo();
    let tags = (media.relations.as_mut())
        .and_then(|r| r.tags.as_mut())
        .unwrap();
    *tags = vec![reference("t2", Some(40))];
    let details = MediaDetails::new(&media, &names());
    let cat = &details.tags[0];
    assert_eq!(cat.chip.detail.as_deref(), Some("40% · /animals"));
    assert!(!cat.to_validate && cat.model.is_none());
    // Set for good: the Add field shows it present.
    let cat = (add_choices("cat", &names(), &media, false, 2).into_iter())
        .find(|c| c.name == "cat")
        .unwrap();
    assert!(cat.present);
}

#[test]
fn generated_tags_come_after_the_others() {
    let names = Names::new(
        vec![],
        vec![
            tag("g1", "test", "/ai/", true),
            tag("g2", "testarossa", "/ai/", true),
            tag("u1", "tester", "/", false),
            tag("u2", "contest", "/", false),
        ],
        vec![],
        vec![],
        vec![],
    );
    let picked = |limit: usize| -> Vec<String> {
        (tag_choices("tes", &names, &[], limit).into_iter())
            .map(|c| c.name)
            .collect()
    };
    // A person's tags first, even a worse match, then the generated ones.
    assert_eq!(picked(5), ["contest", "tester", "test", "testarossa"]);
    // The generated ones only where there is room left.
    assert_eq!(picked(2), ["contest", "tester"]);
    let added: Vec<String> = (add_choices("tes", &names, &photo(), true, 5).into_iter())
        .map(|c| c.name)
        .collect();
    assert_eq!(added, ["contest", "tester", "test", "testarossa"]);
}

#[test]
fn the_tags_of_the_people_of_a_media_name_who_has_them() {
    let tagged = |id: &str, name: &str, tags: &[&str]| Person {
        tags: Some(tags.iter().map(|t| (*t).to_owned()).collect()),
        ..person(id, name)
    };
    let names = Names {
        people: Items::new(
            vec![
                // t1 is on the media by a person's choice, t2 only by a model's score.
                tagged("p1", "Alice", &["t4", "t1", "t2"]),
                tagged("p2", "Bob", &["t2", "gone"]),
                tagged("p3", "Carol", &["t2"]),
                tagged("p4", "Not on it", &["t5"]),
            ],
            |p| &p.id,
            |p| &p.name,
        ),
        ..names()
    };
    let mut media = photo();
    let relations = media.relations.as_mut().unwrap();
    relations.people = Some(["p1", "p2", "p3"].map(|id| reference(id, None)).into());
    relations.tags = Some(vec![reference("t1", None), scored("t2", 85)]);
    let details = MediaDetails::new(&media, &names);
    let shown: Vec<(&str, Option<&str>, &str)> = (details.people_tags.iter())
        .map(|t| {
            let chip = &t.chip;
            (chip.name.as_str(), chip.detail.as_deref(), t.from.as_str())
        })
        .collect();
    assert_eq!(
        shown,
        [
            ("cat", Some("/animals"), "from Alice, Bob and Carol"),
            ("gone", None, "from Bob"),
            ("summer", None, "from Alice"),
        ]
    );
    assert_eq!(details.people_tags[0].people, ["p1", "p2", "p3"]);
    assert!(
        MediaDetails::new(&photo(), &super::Names::default())
            .people_tags
            .is_empty()
    );

    // A person's own, by name, and what their field offers: what they have marked.
    let alice = names.person_item("p1").unwrap();
    let tags = person_tags(alice, &names);
    let shown: Vec<&str> = tags.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(shown, ["beach", "cat", "summer"]);
    let offered: Vec<(String, bool)> = (person_tag_choices("al", &names, &tags, 5).into_iter())
        .map(|c| (c.name, c.present))
        .collect();
    assert_eq!(
        offered,
        [("cat".to_owned(), true), ("alpine".to_owned(), false)]
    );
}

#[test]
fn a_tag_picker_offers_tags_only() {
    let names = names();
    let found = |typed: &str, skip: &[&str]| -> Vec<String> {
        (tag_choices(typed, &names, skip, 5).into_iter())
            .map(|c| c.name)
            .collect()
    };
    // Generated ones too (after the others), never people, series, movies or books.
    assert_eq!(found("al", &[]), ["cat", "alpine"]);
    assert_eq!(found("al", &["t5"]), ["cat"], "the tag itself left out");
    assert_eq!(found("anim", &[]), ["cat"]);
    assert!(found(" ", &[]).is_empty());
    assert!(tag_choices("al", &names, &[], 0).is_empty());
    let cat = tag_choices("cat", &names, &[], 5);
    assert_eq!(
        (
            cat[0].kind,
            cat[0].id.as_str(),
            cat[0].detail.as_deref(),
            cat[0].present
        ),
        (RelationKind::Tag, "t2", Some("/animals"), false)
    );
    assert!(can_create("cats", &names, RelationKind::Tag));
}

#[test]
fn a_tag_picker_leaves_out_the_ai_folders_and_creates_at_the_root() {
    let child = |id: &str, name: &str, parent: &str| -> Tag {
        let mut tag = tag(id, name, "/", true);
        tag.parent = Some(parent.into());
        tag
    };
    let tags = vec![
        tag("ai", "ai", "/", false),
        child("wd", "wd-v3", "ai"),
        child("dog", "dog", "wd"),
        child("dogs", "Dogs of ai", "ai"),
        tag("pets", "Pets", "/", false),
    ];
    let names = Names::new(vec![], tags, vec![], vec![], vec![]);
    let found = |typed: &str| -> Vec<String> {
        (tag_choices(typed, &names, &["dog"], 5).into_iter())
            .map(|c| c.id)
            .collect()
    };
    // Not the root `ai` nor a model's folder under it; a tag of `ai` is.
    assert!(found("ai").iter().all(|id| id != "ai"));
    assert!(found("wd").is_empty());
    assert_eq!(found("dogs"), ["dogs"]);
    // A tag created is made at the root: a model's tag of that name does not stop it,
    // nor the tag merged; a root tag of that name does.
    assert!(can_create_tag("Dog", &names, &["dog"]));
    assert!(can_create_tag("dog", &names, &[]));
    assert!(!can_create_tag(" pets ", &names, &[]));
    assert!(can_create_tag("pets", &names, &["pets"]));
    assert!(!can_create_tag("  ", &names, &[]));
    assert_eq!(TagMerge::pick_title("long hair"), "Merge “long hair” into…");
}

#[test]
fn a_tag_chips_menu_is_for_library_admins() {
    let details = MediaDetails::new(&photo(), &names());
    let admin = Access {
        edit: true,
        delete: true,
        admin: true,
    };
    let writer = Access {
        admin: false,
        ..admin
    };
    let sunset = (details.generated_tags.iter())
        .find(|t| t.chip.name == "sunset")
        .unwrap();
    let labels = |chip: &TagChip, access: Access| -> Vec<&str> {
        (tag_menu(chip, access).into_iter())
            .map(TagMenuItem::label)
            .collect()
    };
    assert_eq!(labels(sunset, admin), ["Validate tag", "Merge into a tag…"]);
    assert_eq!(labels(&details.tags[0], admin), ["Merge into a tag…"]);
    assert!(labels(sunset, writer).is_empty());
    assert_eq!(validate_tag().generated, Some(false));
    assert!(validate_tag().name.is_none());
    assert_eq!(
        TagMerge::title("sunset", "Sunsets"),
        "Merge “sunset” into “Sunsets”?"
    );
    assert_eq!(
        TagMerge::description("sunset", "Sunsets"),
        "Its medias, other names and ids go to “Sunsets”, then “sunset” is deleted. This can’t be undone."
    );
    let refused = crate::Error::from_status(403, None, b"{}");
    assert_eq!(
        TagMerge::failure(&refused),
        "Couldn’t merge the tag: you need to be an admin of this library."
    );
}

#[test]
fn episode_labels_say_what_they_have() {
    assert_eq!(episode_label(Some(1), Some(2), None).unwrap(), "S1 · E2");
    assert_eq!(
        episode_label(Some(1), Some(2), Some(4)).unwrap(),
        "S1 · E2–E4"
    );
    assert_eq!(episode_label(Some(1), None, None).unwrap(), "Season 1");
    assert_eq!(episode_label(None, Some(2), None).unwrap(), "Episode 2");
    assert_eq!(episode_label(None, None, None), None);
}

#[test]
fn a_video_shows_its_duration_and_stream() {
    let video = MediaItem {
        item: Media {
            name: "clip.mp4".into(),
            kind: FileType::Video,
            mimetype: "video/mp4".into(),
            duration: Some(65),
            fps: Some(29.97002997),
            vcodecs: Some(vec!["h264".into()]),
            acodecs: Some(vec!["aac".into()]),
            bitrate: Some(12_400_000),
            rating: Some(0.),
            ..Default::default()
        },
        relations: None,
    };
    let details = MediaDetails::new(&video, &Names::default());
    let rows: Vec<(&str, &str)> = (details.info.iter())
        .map(|d| (d.label, d.value.as_str()))
        .collect();
    assert_eq!(
        rows,
        [
            ("Type", "video/mp4"),
            ("Duration", "1:05"),
            ("Video", "29.97 fps · H.264, AAC · 12.4 Mb/s"),
        ]
    );
    assert_eq!(details.rating, None);
    assert!(details.dates.is_empty() && details.place.is_none());
    assert!(is_video(&video.item));
    assert!(!has_relations(&video));
    assert!(has_relations(&photo()));
}

#[test]
fn an_origin_names_its_platform_or_host() {
    let link = |platform: &str, id: &str| RsLink {
        platform: platform.into(),
        id: id.into(),
        ..Default::default()
    };
    assert_eq!(
        origin(&link("twitter", "123")),
        Origin {
            label: "twitter".into(),
            url: None,
            account: None,
        }
    );
    assert_eq!(origin(&link("link", "not a url")).label, "not a url");
    assert_eq!(origin(&link("link", " ")).label, "link");
}

fn posted(user: Option<&str>, name: Option<&str>) -> RsLink {
    RsLink {
        platform: "site".into(),
        id: "post-1".into(),
        user: user.map(Into::into),
        user_name: name.map(Into::into),
        ..Default::default()
    }
}

fn account(user: Option<&str>, name: Option<&str>) -> OriginAccount {
    origin(&posted(user, name)).account.unwrap()
}

#[test]
fn an_origin_names_the_account_that_posted_it() {
    assert_eq!(origin(&posted(None, None)).account, None);
    assert_eq!(origin(&posted(Some(" "), Some(""))).account, None);
    // A link kept as the account by older servers is none.
    let link = Some("https://files.example/d/1");
    assert_eq!(origin(&posted(link, None)).account, None);
    assert_eq!(account(link, Some("Alice A.")).user, None);
    assert_eq!(origin(&posted(Some("@"), None)).account, None);
    assert_eq!(
        origin(&posted(Some("alice"), Some(" Alice A. "))).account,
        Some(OriginAccount {
            platform: "site".into(),
            user: Some("alice".into()),
            name: Some("Alice A.".into()),
        })
    );
    assert_eq!(
        account(Some("alice"), Some("Alice A.")).label(),
        "Alice A. (@alice)"
    );
    assert_eq!(account(Some("@alice"), None).label(), "@alice");
    assert_eq!(account(Some("alice"), Some("Alice")).label(), "@alice");
    assert_eq!(account(None, Some("Alice A.")).label(), "Alice A.");
    assert_eq!(account(None, Some("Alice A.")).handle(), None);
}

#[test]
fn a_person_made_of_an_account_has_it_among_their_links() {
    let profile = RsLink {
        platform: "site".into(),
        kind: Some(RsLinkType::Profile),
        id: "alice".into(),
        ..Default::default()
    };
    let person = account(Some("alice"), Some("Alice A.")).person();
    assert_eq!(person.name, "Alice A.");
    assert_eq!(person.socials, Some(vec![profile.clone()]));
    let person = account(Some("@alice"), None).person();
    assert_eq!(person.name, "alice");
    assert_eq!(person.socials.unwrap()[0].id, "@alice");
    let person = account(None, Some("Alice A.")).person();
    assert_eq!(person.name, "Alice A.");
    assert_eq!(person.socials, None);
    #[cfg(feature = "mirror")]
    {
        let change = account(Some("alice"), Some("Alice A.")).add_to_person();
        assert_eq!(change.unwrap().add_socials, Some(vec![profile]));
        assert_eq!(account(None, Some("Alice A.")).add_to_person(), None);
    }
    // A plain link's account has no link of a platform.
    let plain = OriginAccount {
        platform: "link".into(),
        ..account(Some("alice"), None)
    };
    assert_eq!(plain.social(), None);
    assert_eq!(plain.person().socials, None);
}

#[test]
fn an_account_tells_who_has_it() {
    let with = |id: &str, platform: &str, handle: &str| Person {
        socials: Some(vec![RsLink {
            platform: platform.into(),
            id: handle.into(),
            ..Default::default()
        }]),
        ..person(id, id)
    };
    let names = Names::new(
        vec![
            with("p1", "site", "@Alice"),
            with("p2", "other", "alice"),
            person("p3", "alice"),
        ],
        vec![],
        vec![],
        vec![],
        vec![],
    );
    assert_eq!(account(Some("alice"), None).people(&names), ["p1"]);
    assert!(account(Some("bob"), None).people(&names).is_empty());
    assert!(account(None, Some("alice")).people(&names).is_empty());
    let on_x = OriginAccount {
        platform: "twitter".into(),
        ..account(Some("alice"), None)
    };
    let names = Names::new(
        vec![with("p4", "x", "alice")],
        vec![],
        vec![],
        vec![],
        vec![],
    );
    assert_eq!(on_x.people(&names), ["p4"]);
}

fn choices(typed: &str, media: &MediaItem, generated: bool) -> Vec<(RelationKind, String)> {
    (add_choices(typed, &names(), media, generated, 2).into_iter())
        .map(|c| (c.kind, c.name))
        .collect()
}

#[test]
fn the_add_field_marks_what_the_media_has() {
    let bare = MediaItem::default();
    let found = |kind: RelationKind, name: &str| (kind, name.to_owned());
    assert_eq!(
        choices("al", &bare, false),
        [
            found(RelationKind::Person, "Alice"),
            found(RelationKind::Person, "Bob Alison"),
            // In "/animals".
            found(RelationKind::Tag, "cat"),
            found(RelationKind::Serie, "Alps trip"),
            found(RelationKind::Movie, "Alien"),
            found(RelationKind::Book, "Alice in Wonderland"),
        ],
        "the name's start first, then a word's, then a path; generated tags left out"
    );
    // The words typed, in any order, each in the name or the path.
    for typed in ["animals ca", "ca animals", "anim cat"] {
        assert_eq!(
            choices(typed, &bare, false),
            [found(RelationKind::Tag, "cat")],
            "{typed}"
        );
    }
    assert!(choices("cat dog", &bare, false).is_empty());
    // Generated tags shown too, after the others.
    let tags: Vec<_> = (choices("al", &bare, true).into_iter())
        .filter(|(kind, _)| *kind == RelationKind::Tag)
        .collect();
    assert_eq!(
        tags,
        [
            found(RelationKind::Tag, "cat"),
            found(RelationKind::Tag, "alpine")
        ]
    );
    assert!(choices(" ", &bare, true).is_empty());
    assert_eq!(
        choices("elo", &bare, false),
        [found(RelationKind::Person, "Élodie")]
    );

    // What the media has is there, marked present, but a model's score is offered to
    // validate.
    let media = photo();
    let present = |typed: &str, generated: bool| -> Vec<(RelationKind, String, bool)> {
        (add_choices(typed, &names(), &media, generated, 2).into_iter())
            .map(|c| (c.kind, c.name, c.present))
            .collect()
    };
    let offered = present("a", true);
    assert!(offered.contains(&(RelationKind::Person, "Alice".into(), true)));
    assert!(offered.contains(&(RelationKind::Movie, "Alien".into(), true)));
    assert!(
        present("alp", true).contains(&(RelationKind::Tag, "alpine".into(), false)),
        "90 %"
    );
    assert!(present("beach", false).contains(&(RelationKind::Tag, "beach".into(), true)));
    assert!(present("cat", false).contains(&(RelationKind::Tag, "cat".into(), false)));
    assert!(
        (add_choices("al", &names(), &bare, true, 5).iter()).all(|c| !c.present),
        "a bare media has nothing"
    );
    // A generated tag it has for sure shows, set, even with the generated ones hidden.
    assert!(
        !present("sun", false)
            .iter()
            .any(|(_, name, _)| name == "sunset")
    );
    let mut sure = photo();
    let tags = (sure.relations.as_mut())
        .and_then(|r| r.tags.as_mut())
        .unwrap();
    tags.retain(|t| t.id != "t3");
    tags.push(reference("t3", Some(100)));
    let sunset = (add_choices("sun", &names(), &sure, false, 2).into_iter())
        .find(|c| c.name == "sunset")
        .map(|c| c.present);
    assert_eq!(sunset, Some(true));
    let cat = add_choices("cat", &names(), &bare, false, 5);
    assert_eq!(cat[0].detail.as_deref(), Some("/animals"));
}

#[test]
fn offers_to_create_what_has_no_exact_name() {
    let names = names();
    assert!(!can_create("alice", &names, RelationKind::Person));
    assert!(!can_create(" ELODIE ", &names, RelationKind::Person));
    assert!(can_create("Ali", &names, RelationKind::Person));
    assert!(can_create("alice", &names, RelationKind::Tag));
    assert!(!can_create("  ", &names, RelationKind::Tag));
}

#[test]
fn a_person_picker_lists_people_by_name() {
    let names = names();
    let all: Vec<&str> = names.people().map(|p| p.name.as_str()).collect();
    assert_eq!(all, ["Alice", "Bob Alison", "Élodie"]);
    let first: Vec<String> = (names.person_choices("", 2).into_iter())
        .map(|c| c.name)
        .collect();
    assert_eq!(first, ["Alice", "Bob Alison"]);
    let found: Vec<String> = (names.person_choices("ali", 5).into_iter())
        .map(|c| c.name)
        .collect();
    assert_eq!(found, ["Alice", "Bob Alison"]);
    assert_eq!(names.person_item("p2").unwrap().name, "Élodie");
    assert_eq!(names.serie_item("s1").unwrap().name, "Alps trip");
    assert_eq!(names.serie("nope"), None);
}

#[cfg(feature = "mirror")]
#[test]
fn chips_add_and_remove_through_the_queue() {
    let added = add_action("m", RelationKind::Tag, "t2");
    assert_eq!(
        added,
        Action::MediaAddTags {
            media: "m".into(),
            tags: vec![reference("t2", None)]
        }
    );
    assert_eq!(
        add_action("m", RelationKind::Movie, "f1"),
        Action::MediaMovie {
            media: "m".into(),
            movie: "f1".into()
        }
    );
    let details = MediaDetails::new(&photo(), &names());
    assert_eq!(
        remove_action("m", &details.series[1]),
        Action::MediaRemoveSeries {
            media: "m".into(),
            series: vec![FileEpisode {
                id: "s1".into(),
                season: Some(3),
                episode: None,
                episode_to: None,
            }]
        }
    );
    assert_eq!(
        remove_action("m", details.movie.as_ref().unwrap()),
        Action::MediaRemoveMovie {
            media: "m".into(),
            movie: details.movie.as_ref().unwrap().id.clone()
        }
    );
    let pasted = paste_tags_action("m", &[reference("t1", Some(80)), scored("t2", 90)]);
    assert_eq!(pasted.describe(), "Add 2 tags to media");
    // Pasted, a tag is a person's choice, as the server keeps it.
    assert_eq!(
        pasted,
        Action::MediaAddTags {
            media: "m".into(),
            tags: vec![reference("t1", None), reference("t2", None)],
        }
    );
}

#[test]
fn a_typed_place_reads_with_a_comma_or_spaces() {
    assert_eq!(parse_place("48.8566, 2.3522"), Some((48.8566, 2.3522)));
    assert_eq!(parse_place("48.8566,2.3522"), Some((48.8566, 2.3522)));
    assert_eq!(parse_place(" -33.9  151.2 "), Some((-33.9, 151.2)));
    assert_eq!(parse_place("48.8566"), None);
    assert_eq!(parse_place("91, 2"), None);
    assert_eq!(parse_place("1, 2, 3"), None);
    assert_eq!(parse_place("north, east"), None);
}

#[test]
fn faces_split_by_whether_they_have_a_person() {
    let face = |id: &str, person: Option<&str>, confidence: Option<f32>| FaceEmbedding {
        id: id.into(),
        embedding: Vec::new(),
        media_ref: None,
        bbox: None,
        confidence,
        pose: None,
        person_id: person.map(str::to_owned),
    };
    let rows = faces(
        vec![
            face("f1", Some("p1"), Some(0.916)),
            face("f2", None, None),
            face("f3", Some("gone"), Some(0.5)),
        ],
        &names(),
    );
    let assigned: Vec<(&str, &str, Option<&str>)> = (rows.assigned.iter())
        .map(|f| {
            let person = f.person.as_ref().unwrap();
            (f.id.as_str(), person.name.as_str(), f.confidence.as_deref())
        })
        .collect();
    assert_eq!(
        assigned,
        [("f1", "Alice", Some("92%")), ("f3", "gone", Some("50%"))]
    );
    assert_eq!(rows.unassigned[0].id, "f2");
    assert_eq!(rows.unassigned[0].confidence, None);
}

#[test]
fn a_title_is_edited_by_admins_and_deleted_with_the_write_role() {
    let access = |roles: serde_json::Value| {
        let library: ServerLibraryForRead = serde_json::from_value(serde_json::json!({
            "id": "l", "name": "L", "type": "movies", "roles": roles
        }))
        .unwrap();
        let access = title_access(&library);
        (access.edit, access.delete, access.delete_files)
    };
    assert_eq!(access(serde_json::json!(["read"])), (false, false, false));
    assert_eq!(access(serde_json::json!(["write"])), (false, true, false));
    assert_eq!(access(serde_json::json!(["admin"])), (true, true, true));
    assert_eq!(
        access(serde_json::Value::Null),
        (true, true, true),
        "the server's admin"
    );
}

#[test]
fn access_follows_roles_and_the_uploader() {
    let library = |roles: serde_json::Value| -> ServerLibraryForRead {
        serde_json::from_value(serde_json::json!({
            "id": "l", "name": "L", "type": "photos", "roles": roles
        }))
        .unwrap()
    };
    let media = photo().item;
    let read = library(serde_json::json!(["read"]));
    assert_eq!(access(&read, &media, Some("u2")), Access::default());
    assert_eq!(
        access(&read, &media, Some("u1")),
        Access {
            edit: true,
            delete: true,
            admin: false
        },
        "the uploader"
    );
    assert_eq!(
        access(&library(serde_json::json!(["write"])), &media, None),
        Access {
            edit: true,
            delete: false,
            admin: false
        }
    );
    let all = Access {
        edit: true,
        delete: true,
        admin: true,
    };
    assert_eq!(
        access(&library(serde_json::json!(["admin"])), &media, None),
        all
    );
    assert_eq!(access(&library(serde_json::Value::Null), &media, None), all);
}

#[test]
fn a_turned_photo_shows_its_sides_swapped() {
    let turned = Media {
        width: Some(4000),
        height: Some(3000),
        orientation: Some(6),
        ..Default::default()
    };
    assert_eq!(shown_size(&turned), (3000, 4000));
    let upright = Media {
        orientation: Some(1),
        ..turned.clone()
    };
    assert_eq!(shown_size(&upright), (4000, 3000));
    // An AVIF's size is that of its picture, turned already.
    let avif = Media {
        mimetype: "image/avif".into(),
        ..turned
    };
    assert_eq!(shown_size(&avif), (4000, 3000));
}
