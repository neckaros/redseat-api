//! The photo backup's rows in SQLite ([`crate::mirror::photos`]): `photo_backups`, one
//! per library, and `backup_photos`, one per library and device photo (migration 11).

use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, Row, Transaction, params, params_from_iter};

use super::{from_json, library_stored, to_json};
use crate::mirror::photos::{
    BackupCounts, BackupPhoto, DevicePhoto, KnownPhoto, MediaOrigin, PhotoBackupLibrary,
    PhotoFilter, PhotoProblem, PhotoScan, PhotoState,
};

const COLUMNS: &str =
    "library, id, filename, created, state, media, run, attempts, next_try, problem";

/// Ids bound at once: well under SQLite's limit.
const IDS: usize = 500;

fn photo(row: &Row<'_>) -> rusqlite::Result<BackupPhoto> {
    let state: String = row.get(4)?;
    let run: Option<i64> = row.get(6)?;
    let problem: Option<String> = row.get(9)?;
    Ok(BackupPhoto {
        library: row.get(0)?,
        photo: DevicePhoto {
            id: row.get(1)?,
            filename: row.get(2)?,
            created: row.get(3)?,
        },
        state: PhotoState::from_name(&state),
        media: row.get(5)?,
        run: run.and_then(|run| u64::try_from(run).ok()),
        attempts: row.get(7)?,
        next_try: row.get(8)?,
        problem: problem.as_deref().and_then(PhotoProblem::from_name),
    })
}

fn text(value: &str) -> SqlValue {
    SqlValue::Text(value.to_owned())
}

pub(super) fn libraries(conn: &Connection) -> rusqlite::Result<Vec<PhotoBackupLibrary>> {
    conn.prepare_cached("SELECT library, enabled, begun, asked, scan FROM photo_backups")?
        .query_map([], |row| {
            let scan: String = row.get(4)?;
            Ok(PhotoBackupLibrary {
                library: row.get(0)?,
                enabled: row.get(1)?,
                begun: row.get(2)?,
                asked: row.get(3)?,
                // Unreadable: scanned in full again.
                scan: from_json(&scan).unwrap_or_default(),
            })
        })?
        .collect()
}

/// Turns the backup of a library on or off. Off forgets what is not done, and gives
/// those that were being sent; on scans everything again.
pub(super) fn set_enabled(
    tx: &Transaction<'_>,
    library: &str,
    enabled: bool,
) -> rusqlite::Result<Vec<BackupPhoto>> {
    if !library_stored(tx, library)? {
        return Ok(Vec::new());
    }
    let scan = to_json(&PhotoScan::default())?;
    tx.execute(
        "INSERT INTO photo_backups (library, enabled, begun, asked, scan) VALUES (?1, ?2, 0, 0, ?3) \
         ON CONFLICT(library) DO UPDATE SET enabled = excluded.enabled, scan = excluded.scan",
        params![library, enabled, scan],
    )?;
    if enabled {
        return Ok(Vec::new());
    }
    let sending = tx
        .prepare_cached(&format!(
            "SELECT {COLUMNS} FROM backup_photos WHERE library = ?1 AND state = 'sending'"
        ))?
        .query_map([library], photo)?
        .collect::<rusqlite::Result<_>>()?;
    tx.execute(
        "DELETE FROM backup_photos WHERE library = ?1 AND state IN ('waiting', 'sending', 'failed')",
        [library],
    )?;
    Ok(sending)
}

/// Puts a library last in the next pass.
pub(super) fn begin(tx: &Transaction<'_>, library: &str) -> rusqlite::Result<()> {
    tx.execute(
        "UPDATE photo_backups SET begun = (SELECT MAX(begun) FROM photo_backups) + 1 \
         WHERE library = ?1",
        [library],
    )?;
    Ok(())
}

pub(super) fn ask_full_scan(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute("UPDATE photo_backups SET asked = asked + 1", [])?;
    Ok(())
}

/// Adds the photos of a page to a library's queue, those it has left as they are, and
/// saves where the scan is; nothing when its backup was turned off meanwhile. A photo
/// with another name and another date than the one known by its id is another one: the
/// device gave its id again.
pub(super) fn add(
    tx: &Transaction<'_>,
    library: &str,
    photos: &[DevicePhoto],
    scan: &PhotoScan,
) -> rusqlite::Result<bool> {
    let saved = tx.execute(
        "UPDATE photo_backups SET scan = ?2 WHERE library = ?1 AND enabled = 1",
        params![library, to_json(scan)?],
    )?;
    if saved == 0 {
        return Ok(false);
    }
    let mut insert = tx.prepare_cached(
        "INSERT INTO backup_photos (library, id, filename, created) VALUES (?1, ?2, ?3, ?4) \
         ON CONFLICT(library, id) DO UPDATE SET filename = excluded.filename, \
         created = excluded.created, state = 'waiting', media = NULL, run = NULL, attempts = 0, \
         next_try = 0, problem = NULL, ask = 0 \
         WHERE filename <> excluded.filename AND created <> excluded.created",
    )?;
    for photo in photos {
        insert.execute(params![library, photo.id, photo.filename, photo.created])?;
    }
    Ok(true)
}

/// Keeps the photos another version of the app knows, on or off: done, or never sent
/// again. One here that waits takes what is known; any other stays. False when the
/// library is not stored.
pub(super) fn known(
    tx: &Transaction<'_>,
    library: &str,
    photos: &[KnownPhoto],
) -> rusqlite::Result<bool> {
    if !library_stored(tx, library)? {
        return Ok(false);
    }
    let mut insert = tx.prepare_cached(
        "INSERT INTO backup_photos (library, id, filename, created, state, media) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
         ON CONFLICT(library, id) DO UPDATE SET state = excluded.state, media = excluded.media, \
         attempts = 0, next_try = 0, problem = NULL WHERE state = 'waiting'",
    )?;
    for KnownPhoto { photo, media } in photos {
        let state = match media {
            Some(_) => PhotoState::Done,
            None => PhotoState::Deleted,
        };
        insert.execute(params![
            library,
            photo.id,
            photo.filename,
            photo.created,
            state.name(),
            media
        ])?;
    }
    Ok(true)
}

pub(super) fn read(conn: &Connection, filter: &PhotoFilter) -> rusqlite::Result<Vec<BackupPhoto>> {
    let select = |rest: &str, values: Vec<SqlValue>| -> rusqlite::Result<Vec<BackupPhoto>> {
        conn.prepare_cached(&format!("SELECT {COLUMNS} FROM backup_photos {rest}"))?
            .query_map(params_from_iter(values), photo)?
            .collect()
    };
    let in_library = |library: &Option<String>| match library {
        Some(library) => ("library = ? AND", vec![text(library)]),
        None => ("", Vec::new()),
    };
    // In parts: the marks of a list are as many as its ids.
    let by_id = |start: &str, column: &str, first: Vec<SqlValue>, ids: &[String]| {
        let mut found = Vec::new();
        for ids in ids.chunks(IDS) {
            let marks = vec!["?"; ids.len()].join(",");
            let mut values = first.clone();
            values.extend(ids.iter().map(|id| text(id)));
            found.extend(select(
                &format!("WHERE {start} {column} IN ({marks})"),
                values,
            )?);
        }
        Ok(found)
    };
    match filter {
        PhotoFilter::Due {
            library,
            now,
            after,
            limit,
        } => {
            let mut values = vec![text(library), SqlValue::Integer(*now)];
            let mut rest = "WHERE library = ? AND state = 'waiting' AND next_try <= ?".to_owned();
            if let Some((created, id)) = after {
                rest.push_str(" AND (created, id) > (?, ?)");
                values.extend([SqlValue::Integer(*created), text(id)]);
            }
            rest.push_str(" ORDER BY created, id LIMIT ?");
            values.push(SqlValue::Integer(i64::try_from(*limit).unwrap_or(i64::MAX)));
            select(&rest, values)
        }
        PhotoFilter::Photos { library, ids } => {
            let (start, first) = in_library(library);
            by_id(start, "id", first, ids)
        }
        PhotoFilter::Medias { library, ids } => by_id(
            "library = ? AND state = 'done' AND",
            "media",
            vec![text(library)],
            ids,
        ),
        PhotoFilter::State { library, state } => {
            let (start, mut values) = in_library(library);
            values.push(text(state.name()));
            select(
                &format!("WHERE {start} state = ? ORDER BY created, id"),
                values,
            )
        }
        PhotoFilter::ToDelete => select(
            "WHERE ask = 1 AND state = 'deleted' ORDER BY created, id",
            Vec::new(),
        ),
    }
}

/// Saves where these photos stand (as read, as they are now), those still as read: one
/// forgotten since (its backup turned off, its library removed) stays forgotten, and
/// what came of a transfer says nothing of a later one, nor of another photo the device
/// gave its id since ([`add`]). Whether there was any.
pub(super) fn update(
    tx: &Transaction<'_>,
    photos: &[(BackupPhoto, BackupPhoto)],
) -> rusqlite::Result<bool> {
    let mut update = tx.prepare_cached(
        "UPDATE backup_photos SET state = ?3, media = ?4, run = ?5, attempts = ?6, \
         next_try = ?7, problem = ?8, ask = 0 \
         WHERE library = ?1 AND id = ?2 AND filename = ?9 AND created = ?10 \
         AND state = ?11 AND run IS ?12",
    )?;
    let mut found = false;
    let run = |row: &BackupPhoto| row.run.and_then(|run| i64::try_from(run).ok());
    for (read, row) in photos {
        found |= update.execute(params![
            read.library,
            read.photo.id,
            row.state.name(),
            row.media,
            run(row),
            row.attempts,
            row.next_try,
            row.problem.map(PhotoProblem::name),
            read.photo.filename,
            read.photo.created,
            read.state.name(),
            run(read),
        ])? > 0;
    }
    Ok(found)
}

/// Makes the photos refused, or waiting for their next try, due now.
pub(super) fn retry(
    tx: &Transaction<'_>,
    library: Option<&str>,
    ids: Option<&[String]>,
) -> rusqlite::Result<()> {
    const SET: &str = "UPDATE backup_photos SET state = 'waiting', attempts = 0, next_try = 0, \
         problem = NULL WHERE (state = 'failed' OR (state = 'waiting' AND next_try > 0)) \
         AND (?1 IS NULL OR library = ?1)";
    match ids {
        None => {
            tx.execute(SET, [library])?;
        }
        Some(ids) => {
            let mut update = tx.prepare_cached(&format!("{SET} AND id = ?2"))?;
            for id in ids {
                update.execute(params![library, id])?;
            }
        }
    }
    Ok(())
}

/// Forgets photos in every library: they are no longer on the device.
pub(super) fn forget(tx: &Transaction<'_>, ids: &[String]) -> rusqlite::Result<()> {
    let mut delete = tx.prepare_cached("DELETE FROM backup_photos WHERE id = ?1")?;
    for id in ids {
        delete.execute([id])?;
    }
    Ok(())
}

/// The user keeps these photos on the device: no longer listed to delete.
pub(super) fn keep(tx: &Transaction<'_>, ids: &[String]) -> rusqlite::Result<()> {
    let mut update =
        tx.prepare_cached("UPDATE backup_photos SET ask = 0 WHERE id = ?1 AND ask = 1")?;
    for id in ids {
        update.execute([id])?;
    }
    Ok(())
}

pub(super) fn counts(conn: &Connection, library: &str) -> rusqlite::Result<BackupCounts> {
    let mut counts = BackupCounts::default();
    let mut statement = conn.prepare_cached(
        "SELECT state, COUNT(*), MIN(next_try) \
         FROM backup_photos WHERE library = ?1 GROUP BY state",
    )?;
    let mut rows = statement.query([library])?;
    while let Some(row) = rows.next()? {
        let state: String = row.get(0)?;
        let count: i64 = row.get(1)?;
        let count = count.max(0) as u64;
        match PhotoState::from_name(&state) {
            PhotoState::Waiting => {
                counts.waiting += count;
                counts.next_try = row.get(2)?;
            }
            PhotoState::Sending => counts.waiting += count,
            PhotoState::Done => counts.done = count,
            PhotoState::Failed => counts.failed = count,
            PhotoState::Deleted => {}
        }
    }
    Ok(counts)
}

/// The medias of a library whose origin has this id.
pub(super) fn medias_of_origin(
    conn: &Connection,
    library: &str,
    id: &str,
) -> rusqlite::Result<Vec<MediaOrigin>> {
    conn.prepare_cached(
        "SELECT id, json_extract(data, '$.origin.platform'), json_extract(data, '$.origin.file') \
         FROM medias WHERE library = ?1 AND origin_id = ?2",
    )?
    .query_map([library, id], |row| {
        Ok(MediaOrigin {
            media: row.get(0)?,
            platform: row.get(1)?,
            file: row.get(2)?,
        })
    })?
    .collect()
}

/// The photos linked to these medias, which the server deleted: never sent again, and
/// to ask the user about. A media the copy has is not deleted: it came back since.
pub(super) fn medias_deleted(
    tx: &Transaction<'_>,
    library: &str,
    medias: &[String],
) -> rusqlite::Result<bool> {
    let mut update = tx.prepare_cached(
        "UPDATE backup_photos SET state = 'deleted', ask = 1 \
         WHERE library = ?1 AND media = ?2 AND state = 'done' \
         AND NOT EXISTS (SELECT 1 FROM medias WHERE library = ?1 AND id = ?2)",
    )?;
    let mut found = false;
    for media in medias {
        found |= update.execute([library, media])? > 0;
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The page a scan was reading when the backup was turned off is not added.
    #[test]
    fn nothing_is_added_once_off() {
        let mut conn = Connection::open_in_memory().unwrap();
        super::super::migrate(&mut conn).unwrap();
        (conn.execute(
            "INSERT INTO libraries (id, position, data) VALUES ('l', 0, '{}')",
            [],
        ))
        .unwrap();
        let tx = conn.transaction().unwrap();
        let photos = [DevicePhoto {
            id: "p".to_owned(),
            filename: "p.jpg".to_owned(),
            created: 1,
        }];
        let scan = PhotoScan::default();
        set_enabled(&tx, "l", true).unwrap();
        assert!(add(&tx, "l", &photos, &scan).unwrap());
        assert_eq!(counts(&tx, "l").unwrap().waiting, 1);
        set_enabled(&tx, "l", false).unwrap();
        assert!(!add(&tx, "l", &photos, &scan).unwrap());
        assert_eq!(counts(&tx, "l").unwrap().waiting, 0);
    }

    /// How SQLite reads what the backup asks for each photo: by an index, sorting
    /// nothing.
    #[test]
    fn the_queue_and_the_links_read_their_index() {
        let mut conn = Connection::open_in_memory().unwrap();
        super::super::migrate(&mut conn).unwrap();
        let plan = |sql: &str| -> String {
            let mut statement = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
            let steps: Vec<String> = (statement.query_map([], |row| row.get(3)).unwrap())
                .collect::<rusqlite::Result<_>>()
                .unwrap();
            steps.join("; ")
        };
        let due = plan(
            "SELECT * FROM backup_photos WHERE library = 'l' AND state = 'waiting' \
             AND next_try <= 5 AND (created, id) > (1, 'a') ORDER BY created, id LIMIT 100",
        );
        assert!(due.contains("USING INDEX backup_photos_due"), "{due}");
        assert!(!due.contains("TEMP B-TREE"), "{due}");
        let media = plan(
            "SELECT * FROM backup_photos WHERE library = 'l' AND state = 'done' AND media IN ('m')",
        );
        assert!(media.contains("backup_photos_media"), "{media}");
        let origin = plan("SELECT id FROM medias WHERE library = 'l' AND origin_id = 'p'");
        assert!(origin.contains("medias_origin"), "{origin}");
        let ask = plan("SELECT * FROM backup_photos WHERE ask = 1 AND state = 'deleted'");
        assert!(ask.contains("backup_photos_ask"), "{ask}");
    }
}
