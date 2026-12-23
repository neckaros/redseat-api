//! Migration 6 on a copy of the previous version, and the plans of the title queries.

use rusqlite::{Connection, params_from_iter};
use serde_json::{Value, json};

use super::super::{MIGRATIONS, apply_changes, migrate};
use super::{
    episode_rows, episode_sql, next_up, next_up_sql, tag_counts, tagged_count, title_rows,
    title_sql,
};
use crate::mirror::store::{Changes, Removal, SyncKind};
use crate::mirror::titles::{
    EpisodeQuery, NextUpRule, TitleCondition, TitleOrder, TitleQuery, TitleTable,
};

const LIB: &str = "lib";
const NOW: i64 = 1_800_000_000_000;
const DAY: i64 = 24 * 3600 * 1000;

/// A database at schema `version`, holding the library.
fn database(version: usize) -> Connection {
    let mut conn = Connection::open_in_memory().expect("a database");
    let tx = conn.transaction().expect("a transaction");
    for sql in &MIGRATIONS[..version] {
        tx.execute_batch(sql).expect("a migration");
    }
    tx.pragma_update(None, "user_version", version as i64)
        .expect("the version");
    let library = json!({"id": LIB, "name": "Films", "type": "movies", "roles": ["admin"]});
    tx.execute(
        "INSERT INTO libraries (id, position, data) VALUES (?1, 0, ?2)",
        [LIB.to_owned(), library.to_string()],
    )
    .expect("the library");
    tx.commit().expect("committed");
    conn
}

fn write(conn: &mut Connection, changes: Changes) {
    let tx = conn.transaction().expect("a transaction");
    apply_changes(&tx, LIB, 1, changes).expect("written");
    tx.commit().expect("committed");
}

fn item<T: serde::de::DeserializeOwned>(value: Value) -> T {
    serde_json::from_value(value).expect("an item")
}

fn tags(ids: &[&str]) -> Value {
    json!({"tags": ids.iter().map(|id| json!({"id": id})).collect::<Vec<_>>()})
}

/// Movies, shows, episodes and files as the previous version writes them: tags listed
/// twice, an episode spanning files, a photo linked to a movie.
fn changes() -> Changes {
    let mut changes = Changes::default();
    for n in 0..30_i64 {
        let tagged = match n % 4 {
            0 => tags(&["drama", "comedy"]),
            1 => tags(&["drama", "drama"]),
            2 => tags(&["comedy"]),
            _ => json!({}),
        };
        changes.movies.push(item(json!({
            "id": format!("m{n}"), "name": format!("Movie {}", n % 7),
            "added": NOW - (n % 5) * DAY, "modified": NOW, "year": 2000 + n % 3,
            "imdbRating": (n % 9) as f64 / 2., "watched": if n % 3 == 0 { Some(NOW) } else { None },
            "progress": n * 60_000, "progressModified": NOW - n * DAY, "duration": 100,
            "digitalairdate": NOW + (n - 15) * DAY, "airdate": NOW - n * DAY,
            "posterv": 1, "backgroundv": n % 2, "cardv": 0,
            "relations": tagged,
        })));
        if n % 2 == 0 {
            changes.medias.push(item(json!({
                "id": format!("f{n}"), "name": "f",
                "type": if n % 6 == 0 { "photo" } else { "video" },
                "mimetype": if n % 6 == 0 { "image/jpeg" } else { "video/mp4" },
                "added": 1, "created": 1, "modified": 1,
                "relations": {"movies": [format!("m{n}")]},
            })));
        }
    }
    for n in 0..8_i64 {
        changes.series.push(item(json!({
            "id": format!("s{n}"), "name": format!("Show {}", n % 3), "added": NOW - n * DAY,
            "modified": NOW, "year": 2010, "imdbRating": 7.5, "backgroundv": 1,
            "relations": tags(&["drama"]),
        })));
        for number in 1..=6_i64 {
            changes.episodes.push(item(json!({
                "serie": format!("s{n}"), "season": 1, "number": number,
                "airdate": NOW + (number - 4 + n) * DAY, "duration": 40,
                "watched": if number <= n { Some(NOW - number * DAY) } else { None },
                "modified": 1,
            })));
        }
        changes.medias.push(item(json!({
            "id": format!("e{n}"), "name": "e", "type": "video", "mimetype": "video/mp4",
            "added": 1, "created": 1, "modified": 1,
            "relations": {"series": [{"id": format!("s{n}"), "season": 1, "episode": 2, "episodeTo": 4}]},
        })));
    }
    changes
}

fn queries() -> Vec<TitleQuery> {
    let mut queries = Vec::new();
    for table in [TitleTable::Movies, TitleTable::Series] {
        for order in [
            TitleOrder::Name,
            TitleOrder::Added,
            TitleOrder::Released,
            TitleOrder::Rating,
            TitleOrder::Resumed,
            TitleOrder::DigitalFirst,
            TitleOrder::DigitalLast,
        ] {
            let query = TitleQuery::new(table, order);
            queries.push(query.clone());
            queries.push(query.clone().limit(3));
            for condition in [
                TitleCondition::Finished { now: NOW },
                TitleCondition::Unfinished { now: NOW },
                TitleCondition::Resumed {
                    since: NOW - 10 * DAY,
                },
                TitleCondition::Digital {
                    from: Some(NOW - 5 * DAY),
                    to: Some(NOW),
                },
                TitleCondition::Rated,
                TitleCondition::Backdrop,
                TitleCondition::Available,
                TitleCondition::Tagged(vec!["drama".to_owned()]),
                TitleCondition::Ids(vec!["m3".to_owned(), "s2".to_owned()]),
            ] {
                queries.push(query.clone().with(condition).limit(4));
            }
        }
    }
    queries
}

/// Everything the title queries read, as text.
fn read_all(conn: &Connection) -> Vec<String> {
    let mut read = Vec::new();
    for query in queries() {
        let rows = title_rows(conn, LIB, &query).expect("the rows");
        read.push(format!("{query:?}: {rows:?}"));
    }
    for query in [
        EpisodeQuery::OnDeck { now: NOW, limit: 3 },
        EpisodeQuery::ComingNext { now: NOW, limit: 3 },
        EpisodeQuery::Of(vec!["s1".to_owned(), "s4".to_owned()]),
    ] {
        let rows = episode_rows(conn, LIB, &query).expect("the episodes");
        read.push(format!("{query:?}: {rows:?}"));
    }
    for rule in [NextUpRule::AiredWithFile, NextUpRule::OnAir] {
        let rows = next_up(conn, LIB, NOW, rule, 3).expect("next up");
        read.push(format!("{rule:?}: {rows:?}"));
    }
    for table in [TitleTable::Movies, TitleTable::Series] {
        let mut counts = tag_counts(conn, LIB, table).expect("the counts");
        counts.sort_by(|a, b| a.tag.cmp(&b.tag));
        read.push(format!("{counts:?}"));
        let tags = ["drama".to_owned(), "comedy".to_owned()];
        read.push(format!(
            "{}",
            tagged_count(conn, LIB, table, &tags).expect("a count")
        ));
    }
    read
}

#[test]
fn a_migrated_copy_reads_as_a_new_one() {
    let mut old = database(5);
    // Today's code writes a media's position, text, duration... columns (migrations 8
    // to 12): there for the write, gone again before the migrations, which fill them
    // from the JSON.
    old.execute_batch(
        "ALTER TABLE medias ADD COLUMN lat REAL; ALTER TABLE medias ADD COLUMN long REAL;
         ALTER TABLE medias ADD COLUMN description TEXT;
         ALTER TABLE medias ADD COLUMN duration INTEGER;
         ALTER TABLE medias ADD COLUMN origin_id TEXT;
         ALTER TABLE medias ADD COLUMN vcodecs TEXT;",
    )
    .expect("media columns");
    write(&mut old, changes());
    old.execute_batch(
        "ALTER TABLE medias DROP COLUMN long; ALTER TABLE medias DROP COLUMN lat;
         ALTER TABLE medias DROP COLUMN description; ALTER TABLE medias DROP COLUMN duration;
         ALTER TABLE medias DROP COLUMN origin_id; ALTER TABLE medias DROP COLUMN vcodecs;",
    )
    .expect("media columns dropped");
    migrate(&mut old).expect("migrated");
    let mut new = database(MIGRATIONS.len());
    write(&mut new, changes());
    let version: i64 =
        (old.query_row("PRAGMA user_version", [], |row| row.get(0))).expect("the version");
    assert_eq!(version, MIGRATIONS.len() as i64);
    let read = read_all(&old);
    assert_eq!(read, read_all(&new));
    // The genres were filled from what the titles list (twice counts twice).
    let drama = (read.iter())
        .find(|line| line.contains("tag: \"drama\""))
        .expect("drama counted");
    assert!(drama.contains("titles: 16, uses: 24"), "{drama}");

    // Then kept by the triggers: a title's genres changed, one removed.
    for conn in [&mut old, &mut new] {
        let mut changes = Changes::default();
        changes.movies.push(item(json!({
            "id": "m0", "name": "Movie 0", "added": NOW, "modified": NOW + 1,
            "relations": tags(&["horror"]),
        })));
        changes.removed.push(Removal {
            kind: SyncKind::Movies,
            id: "m1".to_owned(),
            date: None,
        });
        write(conn, changes);
    }
    let read = read_all(&old);
    assert_eq!(read, read_all(&new));
    let counts = tag_counts(&old, LIB, TitleTable::Movies).expect("the counts");
    let uses = |tag: &str| {
        (counts.iter())
            .find(|c| c.tag == tag)
            .map(|c| (c.titles, c.uses))
    };
    assert_eq!(uses("horror"), Some((1, 1)));
    assert_eq!(uses("drama"), Some((14, 21)));
}

/// The plan of `sql`, one line per step.
fn plan(conn: &Connection, sql: &str, values: Vec<rusqlite::types::Value>) -> String {
    let mut statement = conn
        .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
        .expect("a plan");
    let steps = statement
        .query_map(params_from_iter(values), |row| row.get::<_, String>(3))
        .expect("the plan");
    steps
        .map(|step| step.unwrap_or_default())
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn the_title_queries_read_through_the_indexes() {
    let mut conn = database(MIGRATIONS.len());
    write(&mut conn, changes());
    let shelf = |table, order| TitleQuery::new(table, order).limit(20);
    let shelves = [
        (shelf(TitleTable::Movies, TitleOrder::Added), "movies_added"),
        (shelf(TitleTable::Series, TitleOrder::Added), "series_added"),
        (
            shelf(TitleTable::Movies, TitleOrder::Added)
                .with(TitleCondition::Unfinished { now: NOW }),
            "movies_seen_added",
        ),
        (
            shelf(TitleTable::Movies, TitleOrder::Rating).with(TitleCondition::Rated),
            "movies_imdb",
        ),
        (
            shelf(TitleTable::Series, TitleOrder::Rating).with(TitleCondition::Rated),
            "series_imdb",
        ),
        (
            shelf(TitleTable::Movies, TitleOrder::Added)
                .with(TitleCondition::Tagged(vec!["drama".to_owned()])),
            "movie_tags_tag",
        ),
        (
            shelf(TitleTable::Movies, TitleOrder::DigitalFirst).with(TitleCondition::Digital {
                from: Some(NOW),
                to: None,
            }),
            "movies_digital",
        ),
    ];
    for (query, index) in shelves {
        let (sql, values, _) = title_sql(LIB, &query).expect("the SQL");
        let plan = plan(&conn, &sql, values);
        assert!(plan.contains(index), "{query:?}:\n{plan}");
        assert!(
            !plan.contains("SCAN t\n") && !plan.ends_with("SCAN t"),
            "{query:?}:\n{plan}"
        );
    }
    // A show's episodes are read from the index alone.
    for query in [
        EpisodeQuery::OnDeck {
            now: NOW,
            limit: 20,
        },
        EpisodeQuery::ComingNext {
            now: NOW,
            limit: 20,
        },
    ] {
        let (sql, values, _) = episode_sql(LIB, &query).expect("the SQL");
        let plan = plan(&conn, &sql, values);
        assert!(plan.contains("episodes_"), "{query:?}:\n{plan}");
        assert!(!plan.contains("SCAN x"), "{query:?}:\n{plan}");
        if std::env::var_os("SHOW_PLANS").is_some() {
            eprintln!("{query:?}:\n{plan}");
        }
    }
    // Each show started is read through its part of the episodes' index.
    for rule in [NextUpRule::AiredWithFile, NextUpRule::OnAir] {
        let values = vec![LIB.to_owned().into(), NOW.into()];
        let plan = plan(&conn, &next_up_sql(rule), values);
        assert!(plan.contains("INDEX episodes_serie"), "{rule:?}:\n{plan}");
        assert!(
            !plan.contains("SCAN") && !plan.contains("episodes_airdate"),
            "{rule:?}:\n{plan}"
        );
    }
}
