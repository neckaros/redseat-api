//! The title queries ([`crate::mirror::titles`]) on migration 6's columns and indexes.
//!
//! What a file plays is read as `SqliteStore::file_links` reads it: video medias
//! (`type` video, or a `video/` MIME type), a series link with a season and an
//! episode (numbers outside `u32` read as 0), an episode span from `episode` to
//! `episode_to` (or the one episode). A show plays when one of its episodes the copy
//! has plays.

use rusqlite::types::{Value as SqlValue, ValueRef};
use rusqlite::{Connection, Row, params_from_iter};

use crate::mirror::titles::{
    EpisodeQuery, EpisodeRow, NextUp, NextUpRule, RATING_TIE, Ranked, TagCount, TitleCondition,
    TitleKey, TitleOrder, TitleQuery, TitleRow, TitleTable,
};

/// A video media `m`, as `catalog::is_video` reads one.
const VIDEO: &str = "(m.type = 'video' OR json_extract(m.data, '$.mimetype') LIKE 'video/%')";

/// A number of a series link as `file_links` reads it: outside `u32`, 0.
fn whole(column: &str) -> String {
    format!("(CASE WHEN {column} BETWEEN 0 AND 4294967295 THEN {column} ELSE 0 END)")
}

/// The links `l` of a series with a season and an episode, to a video media: what
/// `file_links` counts.
fn episode_links(serie: &str) -> String {
    format!(
        "SELECT 1 FROM media_series l JOIN medias m ON m.library = l.library AND m.id = l.media \
         AND {VIDEO} WHERE l.library = ?1 AND l.serie = {serie} AND l.season IS NOT NULL \
         AND l.episode IS NOT NULL"
    )
}

/// The last episode of link `l`'s span.
fn span_end() -> String {
    let first = whole("l.episode");
    let last = whole("l.episode_to");
    format!("(CASE WHEN l.episode_to IS NULL THEN {first} ELSE MAX({first}, {last}) END)")
}

/// Whether episode `e` has a file.
fn episode_available() -> String {
    format!(
        "EXISTS ({} AND {} = e.season AND e.number BETWEEN {} AND {})",
        episode_links("e.serie"),
        whole("l.season"),
        whole("l.episode"),
        span_end()
    )
}

/// Whether title `t` has a file.
fn title_available(table: TitleTable) -> String {
    match table {
        TitleTable::Movies => format!(
            "EXISTS (SELECT 1 FROM media_movies l JOIN medias m ON m.library = l.library \
             AND m.id = l.media AND {VIDEO} WHERE l.library = ?1 AND l.movie = t.id)"
        ),
        TitleTable::Series => format!(
            "EXISTS ({} AND EXISTS (SELECT 1 FROM episodes e WHERE e.library = ?1 \
             AND e.serie = l.serie AND e.season = {} AND e.number BETWEEN {} AND {}))",
            episode_links("t.id"),
            whole("l.season"),
            whole("l.episode"),
            span_end()
        ),
    }
}

fn table_name(table: TitleTable) -> &'static str {
    match table {
        TitleTable::Movies => "movies",
        TitleTable::Series => "series",
    }
}

fn tags_table(table: TitleTable) -> &'static str {
    match table {
        TitleTable::Movies => "movie_tags",
        TitleTable::Series => "serie_tags",
    }
}

/// The columns of a [`TitleRow`], from `t`.
fn title_columns(table: TitleTable) -> String {
    let own = match table {
        TitleTable::Movies => {
            "t.watched, t.progress, t.progress_modified, t.duration, t.airdate, t.digital"
        }
        TitleTable::Series => "NULL, NULL, NULL, NULL, NULL, NULL",
    };
    format!(
        "t.id, t.name, t.year, t.added, t.modified, t.imdb, {own}, t.posterv, t.backgroundv, \
         t.cardv, {}",
        title_available(table)
    )
}

/// The columns of an [`EpisodeRow`], from `e`.
fn episode_columns() -> String {
    format!(
        "e.serie, e.season, e.number, e.name, e.airdate, e.duration, e.imdb, e.watched, \
         e.progress, e.progress_modified, e.modified, {}",
        episode_available()
    )
}

/// An integer column, a JSON float read as its integer part.
fn int(row: &Row<'_>, index: usize) -> rusqlite::Result<Option<i64>> {
    Ok(match row.get_ref(index)? {
        ValueRef::Integer(value) => Some(value),
        ValueRef::Real(value) => Some(value as i64),
        _ => None,
    })
}

fn unsigned(row: &Row<'_>, index: usize) -> rusqlite::Result<Option<u64>> {
    Ok(int(row, index)?.and_then(|value| u64::try_from(value).ok()))
}

fn rating(row: &Row<'_>, index: usize) -> rusqlite::Result<Option<f32>> {
    Ok(match row.get_ref(index)? {
        ValueRef::Integer(value) => Some(value as f32),
        ValueRef::Real(value) => Some(value as f32),
        _ => None,
    })
}

fn title_row(row: &Row<'_>) -> rusqlite::Result<TitleRow> {
    Ok(TitleRow {
        id: row.get(0)?,
        name: row.get::<_, Option<String>>(1)?.unwrap_or_default(),
        year: int(row, 2)?.and_then(|year| u16::try_from(year).ok()),
        added: unsigned(row, 3)?.unwrap_or(0),
        modified: unsigned(row, 4)?.unwrap_or(0),
        imdb_rating: rating(row, 5)?,
        watched: int(row, 6)?,
        progress: unsigned(row, 7)?,
        progress_modified: unsigned(row, 8)?,
        duration: int(row, 9)?.and_then(|minutes| u32::try_from(minutes).ok()),
        airdate: int(row, 10)?,
        digitalairdate: int(row, 11)?,
        posterv: unsigned(row, 12)?.unwrap_or(0),
        backgroundv: unsigned(row, 13)?.unwrap_or(0),
        cardv: unsigned(row, 14)?.unwrap_or(0),
        available: row.get(15)?,
    })
}

/// An [`EpisodeRow`] from the columns of [`episode_columns`] starting at `at`.
fn episode_row(row: &Row<'_>, at: usize) -> rusqlite::Result<EpisodeRow> {
    let number = |index: usize| -> rusqlite::Result<u32> {
        Ok(int(row, at + index)?
            .and_then(|n| u32::try_from(n).ok())
            .unwrap_or(0))
    };
    Ok(EpisodeRow {
        serie: row.get(at)?,
        season: number(1)?,
        number: number(2)?,
        name: row.get(at + 3)?,
        airdate: int(row, at + 4)?,
        duration: unsigned(row, at + 5)?,
        imdb_rating: rating(row, at + 6)?,
        watched: int(row, at + 7)?,
        progress: unsigned(row, at + 8)?,
        progress_modified: unsigned(row, at + 9)?,
        modified: unsigned(row, at + 10)?.unwrap_or(0),
        available: row.get(at + 11)?,
    })
}

/// How rows tie with the last one a limit keeps.
#[derive(Clone, Copy)]
enum Tie {
    /// The same value.
    Equal,
    /// Within [`RATING_TIE`] below it (a descending rating).
    Rating,
}

fn tied(tie: Tie, boundary: &SqlValue, key: &SqlValue) -> bool {
    let number = |value: &SqlValue| match value {
        SqlValue::Integer(value) => Some(*value as f64),
        SqlValue::Real(value) => Some(*value),
        _ => None,
    };
    match (tie, boundary, key) {
        (_, SqlValue::Null, SqlValue::Null) => true,
        (Tie::Equal, SqlValue::Integer(a), SqlValue::Integer(b)) => a == b,
        (Tie::Equal, a, b) => matches!((number(a), number(b)), (Some(a), Some(b)) if a == b),
        (Tie::Rating, a, b) => {
            matches!((number(a), number(b)), (Some(a), Some(b)) if b >= a - RATING_TIE)
        }
    }
}

/// Runs `sql` (its last column the rank key when `limit` is given) and keeps the first
/// `limit` rows, then those tied with the last; every row without a limit.
fn ranked<T>(
    conn: &Connection,
    sql: &str,
    values: Vec<SqlValue>,
    limit: Option<usize>,
    tie: Tie,
    read: impl Fn(&Row<'_>) -> rusqlite::Result<T>,
) -> rusqlite::Result<Ranked<T>> {
    let mut statement = conn.prepare(sql)?;
    let key_at = statement.column_count().saturating_sub(1);
    let mut rows = statement.query(params_from_iter(values))?;
    let mut found = Vec::new();
    let mut boundary: Option<SqlValue> = None;
    while let Some(row) = rows.next()? {
        if let Some(limit) = limit {
            if found.len() >= limit {
                let key: SqlValue = row.get(key_at)?;
                match &boundary {
                    Some(boundary) if tied(tie, boundary, &key) => {}
                    _ => {
                        return Ok(Ranked {
                            rows: found,
                            complete: false,
                        });
                    }
                }
            } else if found.len() + 1 == limit {
                boundary = Some(row.get(key_at)?);
            }
        }
        found.push(read(row)?);
    }
    Ok(Ranked {
        rows: found,
        complete: true,
    })
}

fn json_list(ids: &[String]) -> rusqlite::Result<SqlValue> {
    Ok(SqlValue::Text(super::to_json(&ids)?))
}

/// The SQL of a condition on title `t`; its values go after those in `values` (`?1`,
/// the library, first).
fn condition(
    table: TitleTable,
    condition: &TitleCondition,
    values: &mut Vec<SqlValue>,
) -> rusqlite::Result<String> {
    let mut value = |value: SqlValue| {
        values.push(value);
        format!("?{}", values.len())
    };
    let movies = table == TitleTable::Movies;
    Ok(match condition {
        TitleCondition::Finished { now } | TitleCondition::Unfinished { now } => {
            // `seen` is 0 or 1: `seen = 0` reads through its index where `NOT` would not.
            if movies {
                return Ok(match condition {
                    TitleCondition::Finished { .. } => "t.seen = 1".to_owned(),
                    _ => "t.seen = 0".to_owned(),
                });
            }
            let finished = {
                let now = value(SqlValue::Integer(*now));
                let aired = format!(
                    "SELECT 1 FROM episodes e WHERE e.library = ?1 AND e.serie = t.id \
                     AND e.season > 0 AND (e.airdate IS NULL OR e.airdate <= {now})"
                );
                format!("(EXISTS ({aired}) AND NOT EXISTS ({aired} AND IFNULL(e.watched, 0) <= 0))")
            };
            match condition {
                TitleCondition::Finished { .. } => finished,
                _ => format!("NOT {finished}"),
            }
        }
        TitleCondition::Resumed { since } if movies => {
            let since = value(SqlValue::Integer(*since));
            format!(
                "(t.seen = 0 AND t.progress > 0 AND (t.duration IS NULL OR t.duration <= 0 \
                 OR t.progress < t.duration * 57060.0) AND (t.progress_modified IS NULL \
                 OR t.progress_modified >= {since}))"
            )
        }
        TitleCondition::Digital { from, to } if movies => {
            let mut sql = "(t.digital IS NOT NULL".to_owned();
            if let Some(from) = from {
                sql.push_str(&format!(
                    " AND t.digital >= {}",
                    value(SqlValue::Integer(*from))
                ));
            }
            if let Some(to) = to {
                sql.push_str(&format!(
                    " AND t.digital <= {}",
                    value(SqlValue::Integer(*to))
                ));
            }
            sql.push(')');
            sql
        }
        TitleCondition::Resumed { .. } | TitleCondition::Digital { .. } => "0".to_owned(),
        TitleCondition::Rated => "t.imdb > 0".to_owned(),
        TitleCondition::Backdrop => "(t.backgroundv > 0 OR t.cardv > 0)".to_owned(),
        TitleCondition::Available => title_available(table),
        TitleCondition::Tagged(tags) => {
            let tags = value(json_list(tags)?);
            format!(
                "t.id IN (SELECT title FROM {} WHERE library = ?1 AND tag IN \
                 (SELECT value FROM json_each({tags})))",
                tags_table(table)
            )
        }
        TitleCondition::Ids(ids) => {
            let ids = value(json_list(ids)?);
            format!("t.id IN (SELECT value FROM json_each({ids}))")
        }
    })
}

pub(super) fn title_rows(
    conn: &Connection,
    library: &str,
    query: &TitleQuery,
) -> rusqlite::Result<Ranked<TitleRow>> {
    // Ranked by their keys first, then only the rows kept read: SQLite would compute
    // every column of every title it sorts. In one transaction, so both see the same.
    let tx = conn.unchecked_transaction()?;
    let (sql, values, tie) = title_sql(library, query)?;
    let Ranked {
        rows: ids,
        complete,
    } = ranked(&tx, &sql, values, query.limit, tie, |row| {
        row.get::<_, i64>(0)
    })?;
    let sql = format!(
        "SELECT {}, t.rowid FROM {} t WHERE t.rowid IN (SELECT value FROM json_each(?2))",
        title_columns(query.table),
        table_name(query.table),
    );
    let mut statement = tx.prepare(&sql)?;
    let list = SqlValue::Text(super::to_json(&ids)?);
    let values = [SqlValue::Text(library.to_owned()), list];
    let mut read: std::collections::HashMap<i64, TitleRow> = statement
        .query_map(params_from_iter(values), |row| {
            Ok((row.get(16)?, title_row(row)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let rows = ids.iter().filter_map(|id| read.remove(id)).collect();
    Ok(Ranked { rows, complete })
}

/// The SQL of a title query's ranking: each title's `rowid` and its rank key, in the
/// query's order; its values, and how its rank key ties.
fn title_sql(library: &str, query: &TitleQuery) -> rusqlite::Result<(String, Vec<SqlValue>, Tie)> {
    let table = query.table;
    let mut values = vec![SqlValue::Text(library.to_owned())];
    let mut filters = vec!["t.library = ?1".to_owned()];
    for each in &query.conditions {
        let sql = condition(table, each, &mut values)?;
        filters.push(sql);
    }
    let airdate = match table {
        TitleTable::Movies => "t.airdate",
        TitleTable::Series => "NULL",
    };
    let digital = match table {
        TitleTable::Movies => "t.digital",
        TitleTable::Series => "NULL",
    };
    // A descending order puts the unknown (NULL) last, as the catalog does.
    let (order, key, tie) = match query.order {
        TitleOrder::Name => ("".to_owned(), "t.id".to_owned(), Tie::Equal),
        TitleOrder::Added => (
            "t.added DESC, ".to_owned(),
            "t.added".to_owned(),
            Tie::Equal,
        ),
        TitleOrder::Released => (
            format!("t.year DESC, {airdate} DESC, "),
            "t.year".to_owned(),
            Tie::Equal,
        ),
        TitleOrder::Rating => ("t.imdb DESC, ".to_owned(), "t.imdb".to_owned(), Tie::Rating),
        TitleOrder::Resumed => {
            // A show is never resumed: its last change.
            let at = match table {
                TitleTable::Movies => "COALESCE(t.progress_modified, t.modified)",
                TitleTable::Series => "t.modified",
            };
            (format!("{at} DESC, "), at.to_owned(), Tie::Equal)
        }
        TitleOrder::DigitalFirst => {
            // The unknown last here too, unless a release is asked anyway.
            let dated =
                (query.conditions.iter()).any(|c| matches!(c, TitleCondition::Digital { .. }));
            let unknown = if dated {
                String::new()
            } else {
                format!("{digital} IS NULL, ")
            };
            (
                format!("{unknown}{digital}, "),
                digital.to_owned(),
                Tie::Equal,
            )
        }
        TitleOrder::DigitalLast => (format!("{digital} DESC, "), digital.to_owned(), Tie::Equal),
    };
    let sql = format!(
        "SELECT t.rowid, {key} FROM {} t WHERE {} ORDER BY {order}t.name COLLATE NOCASE, t.id",
        table_name(table),
        filters.join(" AND ")
    );
    Ok((sql, values, tie))
}

/// The sort keys of the titles of `table` the conditions keep.
pub(super) fn title_keys(
    conn: &Connection,
    library: &str,
    table: TitleTable,
    conditions: &[TitleCondition],
) -> rusqlite::Result<Vec<TitleKey>> {
    let mut values = vec![SqlValue::Text(library.to_owned())];
    let mut filters = vec!["t.library = ?1".to_owned()];
    for each in conditions {
        let sql = condition(table, each, &mut values)?;
        filters.push(sql);
    }
    let airdate = match table {
        TitleTable::Movies => "t.airdate",
        TitleTable::Series => "NULL",
    };
    let sql = format!(
        "SELECT t.id, t.name, t.added, t.year, {airdate}, t.imdb FROM {} t WHERE {}",
        table_name(table),
        filters.join(" AND ")
    );
    let mut statement = conn.prepare(&sql)?;
    let rows = statement.query_map(params_from_iter(values), |row| {
        Ok(TitleKey {
            id: row.get(0)?,
            name: row.get::<_, Option<String>>(1)?.unwrap_or_default(),
            added: unsigned(row, 2)?.unwrap_or(0),
            year: int(row, 3)?.and_then(|year| u16::try_from(year).ok()),
            airdate: int(row, 4)?,
            imdb_rating: rating(row, 5)?,
        })
    })?;
    rows.collect()
}

pub(super) fn episode_rows(
    conn: &Connection,
    library: &str,
    query: &EpisodeQuery,
) -> rusqlite::Result<Ranked<EpisodeRow>> {
    let (sql, values, limit) = episode_sql(library, query)?;
    if let EpisodeQuery::Of(_) = query {
        return ranked(conn, &sql, values, None, Tie::Equal, |row| {
            episode_row(row, 0)
        });
    }
    // As for the titles, ranked first, then only the episodes kept read.
    let tx = conn.unchecked_transaction()?;
    let Ranked {
        rows: ids,
        complete,
    } = match query {
        EpisodeQuery::ComingNext { .. } => coming_next(&tx, &sql, values, limit.unwrap_or(0))?,
        _ => ranked(&tx, &sql, values, limit, Tie::Equal, |row| {
            row.get::<_, i64>(0)
        })?,
    };
    let mut read = episodes_by_rowid(&tx, library, &ids)?;
    let rows = ids.iter().filter_map(|id| read.remove(id)).collect();
    Ok(Ranked { rows, complete })
}

/// The episodes of `ids` (their `rowid`), by id.
fn episodes_by_rowid(
    conn: &Connection,
    library: &str,
    ids: &[i64],
) -> rusqlite::Result<std::collections::HashMap<i64, EpisodeRow>> {
    let sql = format!(
        "SELECT {}, e.rowid FROM episodes e WHERE e.rowid IN (SELECT value FROM json_each(?2))",
        episode_columns()
    );
    let mut statement = conn.prepare(&sql)?;
    let values = [
        SqlValue::Text(library.to_owned()),
        SqlValue::Text(super::to_json(&ids)?),
    ];
    let rows = statement.query_map(params_from_iter(values), |row| {
        Ok((row.get(12)?, episode_row(row, 0)?))
    })?;
    rows.collect()
}

/// Each show's next episode to air (the first by air date, season and number of those
/// airing from `now`), the soonest first: `limit` shows and those tied with the last.
/// `sql` reads the episodes to air in that order (show, `rowid`, air date), each show
/// kept at its first, until the shelf is full.
fn coming_next(
    conn: &Connection,
    sql: &str,
    values: Vec<SqlValue>,
    limit: usize,
) -> rusqlite::Result<Ranked<i64>> {
    let mut statement = conn.prepare(sql)?;
    let mut rows = statement.query(params_from_iter(values))?;
    let mut seen = std::collections::HashSet::new();
    let mut found = Vec::new();
    let mut boundary = None;
    while let Some(row) = rows.next()? {
        let serie: String = row.get(0)?;
        if seen.contains(&serie) {
            continue;
        }
        let airdate = int(row, 2)?;
        if found.len() >= limit && airdate != boundary {
            return Ok(Ranked {
                rows: found,
                complete: false,
            });
        }
        seen.insert(serie);
        found.push(row.get(1)?);
        if found.len() == limit {
            boundary = airdate;
        }
    }
    Ok(Ranked {
        rows: found,
        complete: true,
    })
}

/// The SQL of an episode query, its values and its limit. On Deck and Coming Next
/// rank `rowid`s (with their key); the episodes of shows are read whole.
fn episode_sql(
    library: &str,
    query: &EpisodeQuery,
) -> rusqlite::Result<(String, Vec<SqlValue>, Option<usize>)> {
    Ok(match query {
        EpisodeQuery::OnDeck { now, limit } => {
            let sql = "SELECT e.rowid, e.airdate FROM series s JOIN episodes e ON e.rowid = \
                 (SELECT x.rowid FROM episodes x INDEXED BY episodes_serie WHERE x.library = ?1 \
                 AND x.serie = s.id AND x.season > 0 AND IFNULL(x.watched, 0) <= 0 \
                 AND x.airdate IS NOT NULL AND x.airdate <= ?2 ORDER BY x.season, x.number LIMIT 1) \
                 WHERE s.library = ?1 ORDER BY e.airdate DESC, s.name COLLATE NOCASE, s.id"
                .to_owned();
            let values = vec![SqlValue::Text(library.to_owned()), SqlValue::Integer(*now)];
            (sql, values, Some(*limit))
        }
        EpisodeQuery::ComingNext { now, limit } => {
            // Read by [`coming_next`], which keeps each show's first.
            let sql = "SELECT e.serie, e.rowid, e.airdate FROM episodes e \
                 INDEXED BY episodes_airdate JOIN series s ON s.library = ?1 AND s.id = e.serie \
                 WHERE e.library = ?1 AND e.airdate >= ?2 ORDER BY e.airdate, e.season, e.number"
                .to_owned();
            let values = vec![SqlValue::Text(library.to_owned()), SqlValue::Integer(*now)];
            (sql, values, Some(*limit))
        }
        EpisodeQuery::Of(series) => {
            let sql = format!(
                "SELECT {}, NULL FROM episodes e WHERE e.library = ?1 AND e.serie IN \
                 (SELECT value FROM json_each(?2)) ORDER BY e.serie, e.season, e.number",
                episode_columns()
            );
            let values = vec![SqlValue::Text(library.to_owned()), json_list(series)?];
            (sql, values, None)
        }
    })
}

pub(super) fn next_up(
    conn: &Connection,
    library: &str,
    now: i64,
    rule: NextUpRule,
    limit: usize,
) -> rusqlite::Result<Ranked<NextUp>> {
    let tx = conn.unchecked_transaction()?;
    let values = vec![SqlValue::Text(library.to_owned()), SqlValue::Integer(now)];
    let ranked = ranked(
        &tx,
        &next_up_sql(rule),
        values,
        Some(limit),
        Tie::Equal,
        |row| Ok((row.get::<_, i64>(0)?, int(row, 1)?, int(row, 2)?)),
    )?;
    let ids: Vec<i64> = ranked.rows.iter().map(|(id, _, _)| *id).collect();
    let mut read = episodes_by_rowid(&tx, library, &ids)?;
    let rows = (ranked.rows.into_iter())
        .filter_map(|(id, last_watched, latest_aired)| {
            Some(NextUp {
                episode: read.remove(&id)?,
                last_watched,
                latest_aired,
            })
        })
        .collect();
    Ok(Ranked {
        rows,
        complete: ranked.complete,
    })
}

/// The SQL of [`next_up`]: `?1` the library, `?2` now.
fn next_up_sql(rule: NextUpRule) -> String {
    // A regular episode of show `{serie}` (`x`), through the show's part of the
    // episodes' index: SQLite would read a `MAX(airdate)` from the air dates' index,
    // every show's.
    let regular = |serie: &str| {
        format!(
            "FROM episodes x INDEXED BY episodes_serie WHERE x.library = ?1 \
             AND x.serie = {serie} AND x.season > 0"
        )
    };
    let unwatched = "IFNULL(x.watched, 0) <= 0";
    let (keep, recency) = match rule {
        NextUpRule::AiredWithFile => (
            format!(
                "(e.airdate IS NULL OR e.airdate <= ?2) AND {}",
                episode_available()
            ),
            "MAX(IFNULL(n.last_watched, 0), IFNULL(e.progress_modified, 0), IFNULL(e.airdate, 0))"
                .to_owned(),
        ),
        NextUpRule::OnAir => {
            let low = i64::MIN;
            (
                "e.airdate IS NOT NULL AND e.airdate <= ?2".to_owned(),
                format!(
                    "CASE WHEN n.last_watched IS NULL AND n.latest_aired IS NULL \
                     AND e.progress_modified IS NULL THEN 0 ELSE MAX(IFNULL(n.last_watched, {low}), \
                     IFNULL(n.latest_aired, {low}), IFNULL(e.progress_modified, {low})) END"
                ),
            )
        }
    };
    format!(
        "WITH started AS (SELECT s.id AS serie, s.name AS name FROM series s WHERE s.library = ?1 \
         AND EXISTS (SELECT 1 {regular_s} AND (IFNULL(x.watched, 0) > 0 OR IFNULL(x.progress, 0) > 0))), \
         pick AS (SELECT st.serie, st.name, \
         (SELECT x.rowid {regular_st} AND {unwatched} AND IFNULL(x.progress, 0) > 0 \
          ORDER BY x.season, x.number LIMIT 1) AS resumed, \
         (SELECT x.rowid {regular_st} AND x.watched > 0 \
          ORDER BY x.watched DESC, x.season DESC, x.number DESC LIMIT 1) AS last, \
         (SELECT MAX(x.watched) {regular_st} AND x.watched > 0) AS last_watched, \
         (SELECT MAX(x.airdate) {regular_st} AND {unwatched} AND x.airdate IS NOT NULL \
          AND x.airdate <= ?2) AS latest_aired \
         FROM started st), \
         next AS (SELECT p.serie, p.name, p.last_watched, p.latest_aired, COALESCE(p.resumed, \
         (SELECT x.rowid FROM episodes x, episodes l WHERE l.rowid = p.last AND x.library = ?1 \
          AND x.serie = p.serie AND x.season > 0 AND {unwatched} AND (x.season > l.season \
          OR (x.season = l.season AND x.number > l.number)) ORDER BY x.season, x.number LIMIT 1)) \
         AS episode FROM pick p) \
         SELECT e.rowid, n.last_watched, n.latest_aired, {recency} AS recency FROM next n \
         JOIN episodes e ON e.rowid = n.episode WHERE {keep} \
         ORDER BY recency DESC, n.name COLLATE NOCASE, n.serie",
        regular_s = regular("s.id"),
        regular_st = regular("st.serie"),
    )
}

pub(super) fn tag_counts(
    conn: &Connection,
    library: &str,
    table: TitleTable,
) -> rusqlite::Result<Vec<TagCount>> {
    let sql = format!(
        "SELECT tag, COUNT(DISTINCT title), COUNT(*) FROM {} WHERE library = ?1 GROUP BY tag",
        tags_table(table)
    );
    let mut statement = conn.prepare(&sql)?;
    let rows = statement.query_map([library], |row| {
        Ok(TagCount {
            tag: row.get(0)?,
            titles: unsigned(row, 1)?.unwrap_or(0),
            uses: unsigned(row, 2)?.unwrap_or(0),
        })
    })?;
    rows.collect()
}

pub(super) fn tagged_count(
    conn: &Connection,
    library: &str,
    table: TitleTable,
    tags: &[String],
) -> rusqlite::Result<u64> {
    let sql = format!(
        "SELECT COUNT(DISTINCT title) FROM {} WHERE library = ?1 AND tag IN \
         (SELECT value FROM json_each(?2))",
        tags_table(table)
    );
    let count: i64 = conn.query_row(
        &sql,
        params_from_iter([SqlValue::Text(library.to_owned()), json_list(tags)?]),
        |row| row.get(0),
    )?;
    Ok(u64::try_from(count).unwrap_or(0))
}

#[cfg(test)]
mod tests;
