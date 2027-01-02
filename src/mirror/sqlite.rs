//! [`MirrorStore`] on SQLite: one file per server.
//!
//! One table per kind of item. Each row has the columns that queries and the sync
//! need (library, id, dates, type, rating...) and the item itself as JSON of its shared
//! type (`data`): a new server field needs no migration, only a new indexed column
//! does. Media relations (tags, people, series, movies, books) also go in link tables
//! for the filters. The schema version is SQLite's `user_version`.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, TryLockError};

use redseat_crypto::v2::KnownKeyring;
use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OptionalExtension, Transaction, params, params_from_iter};
use serde::Serialize;

use super::actions::{ActionStatus, QueuedAction};
use super::photos::{
    BackupCounts, BackupPhoto, DevicePhoto, KnownPhoto, MediaOrigin, PhotoBackupLibrary,
    PhotoFilter, PhotoScan,
};
use super::store::{
    BookFile, Changes, EpisodeSpan, FileLinks, HiddenPlace, ItemIds, MEDIA_GEO_MAX_CELLS,
    MirrorStore, SyncKind, SyncState, ThumbRecord, TitleRating, Written,
};
use super::titles::{
    EpisodeQuery, EpisodeRow, NextUp, Ranked, TagCount, TitleCondition, TitleKey, TitleQuery,
    TitleRow, TitleTable,
};
use crate::client::now_ms;
use crate::error::{Error, Result};
use crate::library::MediaItem;
use crate::types::ItemWithRelations;
use crate::types::library::{LibraryType, ServerLibraryForRead};
use crate::types::media::{MediaGeoCell, MediaQuery, RsSort, SqlOrder};

mod photos;
mod titles;

/// The schema version this crate writes. A file with a newer one is refused.
pub const SCHEMA_VERSION: usize = MIGRATIONS.len();

/// The migrations, in order: the version after migration `i` is `i + 1`.
const MIGRATIONS: &[&str] = &[
    // 1: libraries, sync state, items, media links, thumbnails.
    "
    CREATE TABLE libraries (id TEXT PRIMARY KEY NOT NULL, position INTEGER NOT NULL, data TEXT NOT NULL);
    CREATE TABLE sync_state (library TEXT PRIMARY KEY NOT NULL, state TEXT NOT NULL);

    CREATE TABLE medias (
        library TEXT NOT NULL, id TEXT NOT NULL,
        type TEXT, name TEXT, created INTEGER, added INTEGER, modified INTEGER NOT NULL,
        rating REAL, size INTEGER,
        gen INTEGER NOT NULL, data TEXT NOT NULL,
        PRIMARY KEY (library, id));
    CREATE INDEX medias_modified ON medias(library, modified);
    CREATE INDEX medias_added ON medias(library, added);
    CREATE INDEX medias_created ON medias(library, created);
    CREATE INDEX medias_type ON medias(library, type);

    CREATE TABLE media_tags (library TEXT NOT NULL, media TEXT NOT NULL, tag TEXT NOT NULL, conf INTEGER);
    CREATE INDEX media_tags_media ON media_tags(library, media);
    CREATE INDEX media_tags_tag ON media_tags(library, tag);
    CREATE TABLE media_people (library TEXT NOT NULL, media TEXT NOT NULL, person TEXT NOT NULL, conf INTEGER);
    CREATE INDEX media_people_media ON media_people(library, media);
    CREATE INDEX media_people_person ON media_people(library, person);
    CREATE TABLE media_series (library TEXT NOT NULL, media TEXT NOT NULL, serie TEXT NOT NULL,
        season INTEGER, episode INTEGER, episode_to INTEGER);
    CREATE INDEX media_series_media ON media_series(library, media);
    CREATE INDEX media_series_serie ON media_series(library, serie);
    CREATE TABLE media_movies (library TEXT NOT NULL, media TEXT NOT NULL, movie TEXT NOT NULL);
    CREATE INDEX media_movies_media ON media_movies(library, media);
    CREATE INDEX media_movies_movie ON media_movies(library, movie);
    CREATE TABLE media_books (library TEXT NOT NULL, media TEXT NOT NULL, book TEXT NOT NULL);
    CREATE INDEX media_books_media ON media_books(library, media);
    CREATE INDEX media_books_book ON media_books(library, book);

    CREATE TABLE tags (library TEXT NOT NULL, id TEXT NOT NULL, name TEXT, parent TEXT,
        modified INTEGER NOT NULL, gen INTEGER NOT NULL, data TEXT NOT NULL, PRIMARY KEY (library, id));
    CREATE INDEX tags_parent ON tags(library, parent);
    CREATE TABLE people (library TEXT NOT NULL, id TEXT NOT NULL, name TEXT,
        modified INTEGER NOT NULL, gen INTEGER NOT NULL, data TEXT NOT NULL, PRIMARY KEY (library, id));
    CREATE TABLE series (library TEXT NOT NULL, id TEXT NOT NULL, name TEXT,
        modified INTEGER NOT NULL, gen INTEGER NOT NULL, data TEXT NOT NULL, PRIMARY KEY (library, id));
    CREATE TABLE movies (library TEXT NOT NULL, id TEXT NOT NULL, name TEXT,
        modified INTEGER NOT NULL, gen INTEGER NOT NULL, data TEXT NOT NULL, PRIMARY KEY (library, id));
    CREATE TABLE episodes (library TEXT NOT NULL, id TEXT NOT NULL, name TEXT,
        serie TEXT NOT NULL, season INTEGER NOT NULL, number INTEGER NOT NULL,
        modified INTEGER NOT NULL, gen INTEGER NOT NULL, data TEXT NOT NULL, PRIMARY KEY (library, id));
    CREATE INDEX episodes_serie ON episodes(library, serie, season, number);
    CREATE TABLE books (library TEXT NOT NULL, id TEXT NOT NULL, name TEXT,
        modified INTEGER NOT NULL, gen INTEGER NOT NULL, data TEXT NOT NULL, PRIMARY KEY (library, id));

    CREATE TABLE thumbs (library TEXT NOT NULL, media TEXT NOT NULL, size INTEGER NOT NULL,
        version TEXT NOT NULL, accessed INTEGER NOT NULL, PRIMARY KEY (library, media));
    CREATE INDEX thumbs_accessed ON thumbs(accessed);
    ",
    // 2: one index per media sort holding its whole order (`media_order`), the id
    // tie-break included, then `type` for the type filter. A page deep in a library then
    // skips index entries, reads the table for its own rows only, and sorts nothing.
    // The rating sort orders `added` DESC in both orders: one index per order.
    "
    DROP INDEX medias_modified;
    DROP INDEX medias_added;
    DROP INDEX medias_created;
    CREATE INDEX medias_modified ON medias(library, modified, id, type);
    CREATE INDEX medias_added ON medias(library, added, id, type);
    CREATE INDEX medias_created ON medias(library, created, id, type);
    CREATE INDEX medias_name ON medias(library, name COLLATE NOCASE, id, type);
    CREATE INDEX medias_size ON medias(library, size, id, type);
    CREATE INDEX medias_rating_desc ON medias(library, rating, added, id, type);
    CREATE INDEX medias_rating_asc ON medias(library, rating, added DESC, id, type);
    ",
    // 3: the user's changes waiting for the server (`queue.rs`): the action as JSON,
    // sent in `id` order.
    "
    CREATE TABLE actions (id INTEGER PRIMARY KEY AUTOINCREMENT, library TEXT NOT NULL,
        data TEXT NOT NULL, status TEXT NOT NULL, attempts INTEGER NOT NULL,
        created INTEGER NOT NULL, attempted INTEGER, error TEXT, undo TEXT);
    CREATE INDEX actions_library ON actions(library);
    ",
    // 4: the user's ratings of movies, shows and books (`TitleRating`), by key
    // (`movie:<id>`...).
    "
    CREATE TABLE ratings (library TEXT NOT NULL, id TEXT NOT NULL, name TEXT,
        modified INTEGER NOT NULL, gen INTEGER NOT NULL, data TEXT NOT NULL, PRIMARY KEY (library, id));
    ",
    // 5: thumbnail files named by their version (`<key>-<version>`): the records of the
    // older files, named by key alone, are forgotten. The mirror empties a cache without
    // records when it opens (`Mirror::with_parts`): those files go with it.
    "
    DELETE FROM thumbs;
    ",
    // 6: what a movies or shows library's home and grid filter and sort on
    // (`titles.rs`), as columns copied from `data`: reading them parses no JSON (a
    // movie's is tens of KB with its cast). Filled here, then by triggers on every write
    // of `data`, whatever writes it (a sync, the user's change, the action queue).
    // `seen` is a movie watched. Each order has its index, and the episodes' index
    // holds what the next episode of a show needs, so it is read without the rows. The
    // tags a movie or a show lists go in `movie_tags` and `serie_tags` (one row per
    // listing), kept by triggers on every write and removal, for the genre shelves.
    "
    ALTER TABLE movies ADD COLUMN added INTEGER;
    ALTER TABLE movies ADD COLUMN year INTEGER;
    ALTER TABLE movies ADD COLUMN imdb REAL;
    ALTER TABLE movies ADD COLUMN airdate INTEGER;
    ALTER TABLE movies ADD COLUMN digital INTEGER;
    ALTER TABLE movies ADD COLUMN duration INTEGER;
    ALTER TABLE movies ADD COLUMN watched INTEGER;
    ALTER TABLE movies ADD COLUMN progress INTEGER;
    ALTER TABLE movies ADD COLUMN progress_modified INTEGER;
    ALTER TABLE movies ADD COLUMN posterv INTEGER;
    ALTER TABLE movies ADD COLUMN backgroundv INTEGER;
    ALTER TABLE movies ADD COLUMN cardv INTEGER;
    ALTER TABLE movies ADD COLUMN seen INTEGER GENERATED ALWAYS AS (IFNULL(watched, 0) > 0) VIRTUAL;
    UPDATE movies SET added = json_extract(data, '$.added'), year = json_extract(data, '$.year'), imdb = json_extract(data, '$.imdbRating'), airdate = json_extract(data, '$.airdate'), digital = json_extract(data, '$.digitalairdate'), duration = json_extract(data, '$.duration'), watched = json_extract(data, '$.watched'), progress = json_extract(data, '$.progress'), progress_modified = json_extract(data, '$.progressModified'), posterv = json_extract(data, '$.posterv'), backgroundv = json_extract(data, '$.backgroundv'), cardv = json_extract(data, '$.cardv');
    CREATE TRIGGER movies_columns_insert AFTER INSERT ON movies BEGIN
        UPDATE movies SET added = json_extract(new.data, '$.added'), year = json_extract(new.data, '$.year'), imdb = json_extract(new.data, '$.imdbRating'), airdate = json_extract(new.data, '$.airdate'), digital = json_extract(new.data, '$.digitalairdate'), duration = json_extract(new.data, '$.duration'), watched = json_extract(new.data, '$.watched'), progress = json_extract(new.data, '$.progress'), progress_modified = json_extract(new.data, '$.progressModified'), posterv = json_extract(new.data, '$.posterv'), backgroundv = json_extract(new.data, '$.backgroundv'), cardv = json_extract(new.data, '$.cardv') WHERE rowid = new.rowid;
    END;
    CREATE TRIGGER movies_columns_update AFTER UPDATE OF data ON movies BEGIN
        UPDATE movies SET added = json_extract(new.data, '$.added'), year = json_extract(new.data, '$.year'), imdb = json_extract(new.data, '$.imdbRating'), airdate = json_extract(new.data, '$.airdate'), digital = json_extract(new.data, '$.digitalairdate'), duration = json_extract(new.data, '$.duration'), watched = json_extract(new.data, '$.watched'), progress = json_extract(new.data, '$.progress'), progress_modified = json_extract(new.data, '$.progressModified'), posterv = json_extract(new.data, '$.posterv'), backgroundv = json_extract(new.data, '$.backgroundv'), cardv = json_extract(new.data, '$.cardv') WHERE rowid = new.rowid;
    END;
    CREATE INDEX movies_name ON movies(library, name COLLATE NOCASE, id);
    CREATE INDEX movies_added ON movies(library, added);
    CREATE INDEX movies_seen_added ON movies(library, seen, added);
    CREATE INDEX movies_imdb ON movies(library, imdb);
    CREATE INDEX movies_released ON movies(library, year, airdate);
    CREATE INDEX movies_progress ON movies(library, progress);
    CREATE INDEX movies_digital ON movies(library, digital);

    ALTER TABLE series ADD COLUMN added INTEGER;
    ALTER TABLE series ADD COLUMN year INTEGER;
    ALTER TABLE series ADD COLUMN imdb REAL;
    ALTER TABLE series ADD COLUMN posterv INTEGER;
    ALTER TABLE series ADD COLUMN backgroundv INTEGER;
    ALTER TABLE series ADD COLUMN cardv INTEGER;
    UPDATE series SET added = json_extract(data, '$.added'), year = json_extract(data, '$.year'), imdb = json_extract(data, '$.imdbRating'), posterv = json_extract(data, '$.posterv'), backgroundv = json_extract(data, '$.backgroundv'), cardv = json_extract(data, '$.cardv');
    CREATE TRIGGER series_columns_insert AFTER INSERT ON series BEGIN
        UPDATE series SET added = json_extract(new.data, '$.added'), year = json_extract(new.data, '$.year'), imdb = json_extract(new.data, '$.imdbRating'), posterv = json_extract(new.data, '$.posterv'), backgroundv = json_extract(new.data, '$.backgroundv'), cardv = json_extract(new.data, '$.cardv') WHERE rowid = new.rowid;
    END;
    CREATE TRIGGER series_columns_update AFTER UPDATE OF data ON series BEGIN
        UPDATE series SET added = json_extract(new.data, '$.added'), year = json_extract(new.data, '$.year'), imdb = json_extract(new.data, '$.imdbRating'), posterv = json_extract(new.data, '$.posterv'), backgroundv = json_extract(new.data, '$.backgroundv'), cardv = json_extract(new.data, '$.cardv') WHERE rowid = new.rowid;
    END;
    CREATE INDEX series_name ON series(library, name COLLATE NOCASE, id);
    CREATE INDEX series_added ON series(library, added);
    CREATE INDEX series_imdb ON series(library, imdb);
    CREATE INDEX series_year ON series(library, year);

    ALTER TABLE episodes ADD COLUMN airdate INTEGER;
    ALTER TABLE episodes ADD COLUMN duration INTEGER;
    ALTER TABLE episodes ADD COLUMN imdb REAL;
    ALTER TABLE episodes ADD COLUMN watched INTEGER;
    ALTER TABLE episodes ADD COLUMN progress INTEGER;
    ALTER TABLE episodes ADD COLUMN progress_modified INTEGER;
    UPDATE episodes SET airdate = json_extract(data, '$.airdate'), duration = json_extract(data, '$.duration'), imdb = json_extract(data, '$.imdbRating'), watched = json_extract(data, '$.watched'), progress = json_extract(data, '$.progress'), progress_modified = json_extract(data, '$.progressModified');
    CREATE TRIGGER episodes_columns_insert AFTER INSERT ON episodes BEGIN
        UPDATE episodes SET airdate = json_extract(new.data, '$.airdate'), duration = json_extract(new.data, '$.duration'), imdb = json_extract(new.data, '$.imdbRating'), watched = json_extract(new.data, '$.watched'), progress = json_extract(new.data, '$.progress'), progress_modified = json_extract(new.data, '$.progressModified') WHERE rowid = new.rowid;
    END;
    CREATE TRIGGER episodes_columns_update AFTER UPDATE OF data ON episodes BEGIN
        UPDATE episodes SET airdate = json_extract(new.data, '$.airdate'), duration = json_extract(new.data, '$.duration'), imdb = json_extract(new.data, '$.imdbRating'), watched = json_extract(new.data, '$.watched'), progress = json_extract(new.data, '$.progress'), progress_modified = json_extract(new.data, '$.progressModified') WHERE rowid = new.rowid;
    END;
    DROP INDEX episodes_serie;
    CREATE INDEX episodes_serie ON episodes(library, serie, season, number, watched, progress, airdate, progress_modified);
    CREATE INDEX episodes_airdate ON episodes(library, airdate, season, number, serie);

    CREATE TABLE movie_tags (library TEXT NOT NULL, title TEXT NOT NULL, tag TEXT NOT NULL);
    CREATE INDEX movie_tags_tag ON movie_tags(library, tag, title);
    CREATE INDEX movie_tags_title ON movie_tags(library, title);
    CREATE TABLE serie_tags (library TEXT NOT NULL, title TEXT NOT NULL, tag TEXT NOT NULL);
    CREATE INDEX serie_tags_tag ON serie_tags(library, tag, title);
    CREATE INDEX serie_tags_title ON serie_tags(library, title);
    INSERT INTO movie_tags (library, title, tag)
        SELECT m.library, m.id, json_extract(t.value, '$.id') FROM movies m, json_each(m.data, '$.relations.tags') t
        WHERE t.type = 'object' AND json_extract(t.value, '$.id') IS NOT NULL;
    INSERT INTO serie_tags (library, title, tag)
        SELECT s.library, s.id, json_extract(t.value, '$.id') FROM series s, json_each(s.data, '$.relations.tags') t
        WHERE t.type = 'object' AND json_extract(t.value, '$.id') IS NOT NULL;
    CREATE TRIGGER movie_tags_insert AFTER INSERT ON movies BEGIN
        INSERT INTO movie_tags (library, title, tag)
            SELECT new.library, new.id, json_extract(value, '$.id') FROM json_each(new.data, '$.relations.tags')
            WHERE type = 'object' AND json_extract(value, '$.id') IS NOT NULL;
    END;
    CREATE TRIGGER movie_tags_update AFTER UPDATE OF data, library, id ON movies BEGIN
        DELETE FROM movie_tags WHERE library = old.library AND title = old.id;
        INSERT INTO movie_tags (library, title, tag)
            SELECT new.library, new.id, json_extract(value, '$.id') FROM json_each(new.data, '$.relations.tags')
            WHERE type = 'object' AND json_extract(value, '$.id') IS NOT NULL;
    END;
    CREATE TRIGGER movie_tags_delete AFTER DELETE ON movies BEGIN
        DELETE FROM movie_tags WHERE library = old.library AND title = old.id;
    END;
    CREATE TRIGGER serie_tags_insert AFTER INSERT ON series BEGIN
        INSERT INTO serie_tags (library, title, tag)
            SELECT new.library, new.id, json_extract(value, '$.id') FROM json_each(new.data, '$.relations.tags')
            WHERE type = 'object' AND json_extract(value, '$.id') IS NOT NULL;
    END;
    CREATE TRIGGER serie_tags_update AFTER UPDATE OF data, library, id ON series BEGIN
        DELETE FROM serie_tags WHERE library = old.library AND title = old.id;
        INSERT INTO serie_tags (library, title, tag)
            SELECT new.library, new.id, json_extract(value, '$.id') FROM json_each(new.data, '$.relations.tags')
            WHERE type = 'object' AND json_extract(value, '$.id') IS NOT NULL;
    END;
    CREATE TRIGGER serie_tags_delete AFTER DELETE ON series BEGIN
        DELETE FROM serie_tags WHERE library = old.library AND title = old.id;
    END;
    ",
    // 7: the channels of live TV libraries, with their streams and groups in `data`.
    "
    CREATE TABLE channels (library TEXT NOT NULL, id TEXT NOT NULL, name TEXT,
        modified INTEGER NOT NULL, gen INTEGER NOT NULL, data TEXT NOT NULL, PRIMARY KEY (library, id));
    ",
    // 8: where a media was taken, for the area filter (`MediaQuery::gps_square`) and
    // the map cells (`media_geo`): columns copied from `data` here, then written with
    // the media (`write_media`). Its index holds only the medias with a position, with
    // what the map cells read, so they never read the table.
    "
    ALTER TABLE medias ADD COLUMN lat REAL;
    ALTER TABLE medias ADD COLUMN long REAL;
    UPDATE medias SET
        lat = CASE WHEN json_type(data, '$.lat') IN ('integer', 'real') THEN json_extract(data, '$.lat') END,
        long = CASE WHEN json_type(data, '$.long') IN ('integer', 'real') THEN json_extract(data, '$.long') END
        WHERE json_type(data, '$.lat') IS NOT NULL OR json_type(data, '$.long') IS NOT NULL;
    CREATE INDEX medias_position ON medias(library, lat, long, created, added, id)
        WHERE lat IS NOT NULL AND long IS NOT NULL;
    ",
    // 9: what the text search and the duration filter read, as columns copied from
    // `data` here, then written with the media (`write_media`): they read no JSON (a
    // library's `data` is hundreds of MB). Each has an index holding the media's id, so
    // the filter reads the index alone (`media_where`). The tag and people filters'
    // indexes hold the media too: a large tag reads no row of `media_tags`.
    "
    ALTER TABLE medias ADD COLUMN description TEXT;
    ALTER TABLE medias ADD COLUMN duration INTEGER;
    UPDATE medias SET
        description = CASE WHEN json_type(data, '$.description') = 'text' THEN json_extract(data, '$.description') END,
        duration = CASE WHEN json_type(data, '$.duration') IN ('integer', 'real') THEN json_extract(data, '$.duration') END
        WHERE json_type(data, '$.description') IS NOT NULL OR json_type(data, '$.duration') IS NOT NULL;
    CREATE INDEX medias_text ON medias(library, name, description, id);
    CREATE INDEX medias_duration ON medias(library, duration, id) WHERE duration IS NOT NULL;
    DROP INDEX media_tags_tag;
    CREATE INDEX media_tags_tag ON media_tags(library, tag, media, conf);
    DROP INDEX media_people_person;
    CREATE INDEX media_people_person ON media_people(library, person, media, conf);
    ",
    // 10: the tags of each person (`Person::tags`), copied from `data` by triggers on
    // every write and removal, whatever makes it (a sync, the user's change, the action
    // queue): the tag filter finds the medias of the people who have a tag through them
    // (`media_where`). An older version of the app dropped the field when it wrote a
    // person, and their `modified` tells nothing of it: the next sync reads every person
    // again (a kind without a watermark is fetched in full). A state that does not read
    // starts a full sync anyway. Those with tags already are copied here: read again
    // unchanged, they are not written. A row replaced fires no delete trigger, so the
    // insert one clears it first; tags that are no list are none.
    "
    CREATE TABLE people_tags (library TEXT NOT NULL, tag TEXT NOT NULL, person TEXT NOT NULL,
        PRIMARY KEY (library, tag, person)) WITHOUT ROWID;
    CREATE INDEX people_tags_person ON people_tags(library, person);
    INSERT OR IGNORE INTO people_tags (library, tag, person)
        SELECT p.library, t.value, p.id
        FROM people p, json_each(CASE WHEN json_valid(p.data) AND json_type(p.data, '$.tags') = 'array' THEN p.data ELSE '{}' END, '$.tags') t
        WHERE t.type = 'text';
    CREATE TRIGGER people_tags_insert AFTER INSERT ON people BEGIN
        DELETE FROM people_tags WHERE library = new.library AND person = new.id;
        INSERT OR IGNORE INTO people_tags (library, tag, person)
            SELECT new.library, value, new.id
            FROM json_each(CASE WHEN json_valid(new.data) AND json_type(new.data, '$.tags') = 'array' THEN new.data ELSE '{}' END, '$.tags')
            WHERE type = 'text';
    END;
    CREATE TRIGGER people_tags_update AFTER UPDATE OF data, library, id ON people BEGIN
        DELETE FROM people_tags WHERE library = old.library AND person = old.id;
        INSERT OR IGNORE INTO people_tags (library, tag, person)
            SELECT new.library, value, new.id
            FROM json_each(CASE WHEN json_valid(new.data) AND json_type(new.data, '$.tags') = 'array' THEN new.data ELSE '{}' END, '$.tags')
            WHERE type = 'text';
    END;
    CREATE TRIGGER people_tags_delete AFTER DELETE ON people BEGIN
        DELETE FROM people_tags WHERE library = old.library AND person = old.id;
    END;
    UPDATE sync_state SET state = json_remove(state, '$.watermarks.people') WHERE json_valid(state);
    ",
    // 11: the photo backup (`photos.rs`): the libraries it is on for, and one row per
    // library and photo of the device, with the media it is linked to. `ask` marks one
    // whose media was deleted, until the user answers. The indexes give the photos to
    // send in order, those of a media, and those to ask about. The id in a media's
    // origin becomes a column, copied from `data` here, then written with the media
    // (`write_media`): the backup looks for each photo by it.
    "
    CREATE TABLE photo_backups (library TEXT PRIMARY KEY NOT NULL, enabled INTEGER NOT NULL,
        begun INTEGER NOT NULL, asked INTEGER NOT NULL, scan TEXT NOT NULL);
    CREATE TABLE backup_photos (library TEXT NOT NULL, id TEXT NOT NULL,
        filename TEXT NOT NULL, created INTEGER NOT NULL,
        state TEXT NOT NULL DEFAULT 'waiting', media TEXT, run INTEGER,
        attempts INTEGER NOT NULL DEFAULT 0, next_try INTEGER NOT NULL DEFAULT 0,
        problem TEXT, ask INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY (library, id));
    CREATE INDEX backup_photos_id ON backup_photos(id);
    CREATE INDEX backup_photos_due ON backup_photos(library, state, created, id, next_try);
    CREATE INDEX backup_photos_media ON backup_photos(library, media) WHERE media IS NOT NULL;
    CREATE INDEX backup_photos_ask ON backup_photos(created, id) WHERE ask = 1;
    ALTER TABLE medias ADD COLUMN origin_id TEXT;
    UPDATE medias SET origin_id = json_extract(data, '$.origin.id')
        WHERE json_type(data, '$.origin.id') = 'text';
    CREATE INDEX medias_origin ON medias(library, origin_id) WHERE origin_id IS NOT NULL;
    ",
    // 12: the duration as a sort, one without a duration as 0 (`sort_column`): an index
    // of every media with that value, then the id and the type as the other sorts' (2).
    // The video codecs become a column, separated by commas as the server
    // keeps them, copied from `data` here, then written with the media (`write_media`),
    // with an index holding the media's id for the filter and the list of codecs.
    "
    CREATE INDEX medias_duration_sort ON medias(library, IFNULL(duration, 0), id, type);
    ALTER TABLE medias ADD COLUMN vcodecs TEXT;
    UPDATE medias SET vcodecs =
        (SELECT group_concat(value, ',') FROM json_each(medias.data, '$.vcodecs') WHERE type = 'text')
        WHERE json_type(data, '$.vcodecs') = 'array';
    CREATE INDEX medias_vcodecs ON medias(library, vcodecs, id) WHERE vcodecs IS NOT NULL;
    ",
    // 13: the shape a media shows at (`library::shown_size`), its width over its height
    // in thousandths, for a grid of rows whose cells have the medias' shapes. A column
    // copied from `data` here, then written with the media (`write_media`), and the last
    // one of every sort's index: the shapes of a whole library, in any order, are read
    // from the index alone, never past the `data` of each media (seconds).
    "
    ALTER TABLE medias ADD COLUMN shape INTEGER;
    UPDATE medias SET shape = (
        SELECT CASE WHEN w > 0 AND h > 0 THEN MAX(1, CAST(ROUND(
            CASE WHEN turned THEN 1000.0 * h / w ELSE 1000.0 * w / h END) AS INTEGER)) END
        FROM (SELECT json_extract(data, '$.width') AS w, json_extract(data, '$.height') AS h,
            IFNULL(json_extract(data, '$.orientation') BETWEEN 5 AND 8
                AND IFNULL(json_extract(data, '$.mimetype'), '') <> 'image/avif', 0) AS turned))
        WHERE CASE WHEN json_valid(data) THEN json_type(data, '$.width') = 'integer'
            AND json_type(data, '$.height') = 'integer' END;
    DROP INDEX medias_modified;
    DROP INDEX medias_added;
    DROP INDEX medias_created;
    DROP INDEX medias_name;
    DROP INDEX medias_size;
    DROP INDEX medias_rating_desc;
    DROP INDEX medias_rating_asc;
    DROP INDEX medias_duration_sort;
    CREATE INDEX medias_modified ON medias(library, modified, id, type, shape);
    CREATE INDEX medias_added ON medias(library, added, id, type, shape);
    CREATE INDEX medias_created ON medias(library, created, id, type, shape);
    CREATE INDEX medias_name ON medias(library, name COLLATE NOCASE, id, type, shape);
    CREATE INDEX medias_size ON medias(library, size, id, type, shape);
    CREATE INDEX medias_rating_desc ON medias(library, rating, added, id, type, shape);
    CREATE INDEX medias_rating_asc ON medias(library, rating, added DESC, id, type, shape);
    CREATE INDEX medias_duration_sort ON medias(library, IFNULL(duration, 0), id, type, shape);
    ",
    // 14: what this device remembers of the keyrings of the encrypted libraries.
    "
    CREATE TABLE known_keyrings (library TEXT PRIMARY KEY NOT NULL, key_id TEXT NOT NULL,
        revision INTEGER NOT NULL, v1_dropped INTEGER NOT NULL);
    ",
];

/// Takes migrations 6 to 14 back, for tests that make a copy of an older version from
/// a new one (then `user_version` set back).
#[cfg(test)]
pub(crate) const UNDO_MIGRATIONS_6_TO_14: &str = "
    DROP TABLE known_keyrings;
    DROP INDEX medias_duration_sort;
    DROP INDEX medias_modified;
    DROP INDEX medias_added;
    DROP INDEX medias_created;
    DROP INDEX medias_name;
    DROP INDEX medias_size;
    DROP INDEX medias_rating_desc;
    DROP INDEX medias_rating_asc;
    ALTER TABLE medias DROP COLUMN shape;
    CREATE INDEX medias_modified ON medias(library, modified, id, type);
    CREATE INDEX medias_added ON medias(library, added, id, type);
    CREATE INDEX medias_created ON medias(library, created, id, type);
    CREATE INDEX medias_name ON medias(library, name COLLATE NOCASE, id, type);
    CREATE INDEX medias_size ON medias(library, size, id, type);
    CREATE INDEX medias_rating_desc ON medias(library, rating, added, id, type);
    CREATE INDEX medias_rating_asc ON medias(library, rating, added DESC, id, type);
    DROP INDEX medias_vcodecs;
    ALTER TABLE medias DROP COLUMN vcodecs;
    DROP TABLE photo_backups;
    DROP TABLE backup_photos;
    DROP INDEX medias_origin;
    ALTER TABLE medias DROP COLUMN origin_id;
    DROP TRIGGER people_tags_insert;
    DROP TRIGGER people_tags_update;
    DROP TRIGGER people_tags_delete;
    DROP TABLE people_tags;
    DROP INDEX medias_text;
    DROP INDEX medias_duration;
    DROP INDEX media_tags_tag;
    CREATE INDEX media_tags_tag ON media_tags(library, tag);
    DROP INDEX media_people_person;
    CREATE INDEX media_people_person ON media_people(library, person);
    ALTER TABLE medias DROP COLUMN duration;
    ALTER TABLE medias DROP COLUMN description;
    DROP INDEX medias_position;
    ALTER TABLE medias DROP COLUMN long;
    ALTER TABLE medias DROP COLUMN lat;
    DROP TABLE channels;
    DROP TRIGGER movies_columns_insert;
    DROP TRIGGER movies_columns_update;
    DROP TRIGGER series_columns_insert;
    DROP TRIGGER series_columns_update;
    DROP TRIGGER episodes_columns_insert;
    DROP TRIGGER episodes_columns_update;
    DROP TRIGGER movie_tags_insert;
    DROP TRIGGER movie_tags_update;
    DROP TRIGGER movie_tags_delete;
    DROP TABLE movie_tags;
    DROP TRIGGER serie_tags_insert;
    DROP TRIGGER serie_tags_update;
    DROP TRIGGER serie_tags_delete;
    DROP TABLE serie_tags;
    DROP INDEX movies_name;
    DROP INDEX movies_added;
    DROP INDEX movies_seen_added;
    DROP INDEX movies_imdb;
    DROP INDEX movies_released;
    DROP INDEX movies_progress;
    DROP INDEX movies_digital;
    DROP INDEX series_name;
    DROP INDEX series_added;
    DROP INDEX series_imdb;
    DROP INDEX series_year;
    DROP INDEX episodes_serie;
    DROP INDEX episodes_airdate;
    CREATE INDEX episodes_serie ON episodes(library, serie, season, number);
    ALTER TABLE movies DROP COLUMN seen;
    ALTER TABLE movies DROP COLUMN added;
    ALTER TABLE movies DROP COLUMN year;
    ALTER TABLE movies DROP COLUMN imdb;
    ALTER TABLE movies DROP COLUMN airdate;
    ALTER TABLE movies DROP COLUMN digital;
    ALTER TABLE movies DROP COLUMN duration;
    ALTER TABLE movies DROP COLUMN watched;
    ALTER TABLE movies DROP COLUMN progress;
    ALTER TABLE movies DROP COLUMN progress_modified;
    ALTER TABLE movies DROP COLUMN posterv;
    ALTER TABLE movies DROP COLUMN backgroundv;
    ALTER TABLE movies DROP COLUMN cardv;
    ALTER TABLE series DROP COLUMN added;
    ALTER TABLE series DROP COLUMN year;
    ALTER TABLE series DROP COLUMN imdb;
    ALTER TABLE series DROP COLUMN posterv;
    ALTER TABLE series DROP COLUMN backgroundv;
    ALTER TABLE series DROP COLUMN cardv;
    ALTER TABLE episodes DROP COLUMN airdate;
    ALTER TABLE episodes DROP COLUMN duration;
    ALTER TABLE episodes DROP COLUMN imdb;
    ALTER TABLE episodes DROP COLUMN watched;
    ALTER TABLE episodes DROP COLUMN progress;
    ALTER TABLE episodes DROP COLUMN progress_modified;
";

const MEDIA_LINK_TABLES: [&str; 5] = [
    "media_tags",
    "media_people",
    "media_series",
    "media_movies",
    "media_books",
];

fn storage(error: impl std::fmt::Display) -> Error {
    Error::storage(format!("local copy: {error}"))
}

/// The table of a kind; `None` for the deletions list.
fn table(kind: SyncKind) -> Option<&'static str> {
    Some(match kind {
        SyncKind::Tags => "tags",
        SyncKind::People => "people",
        SyncKind::Series => "series",
        SyncKind::Movies => "movies",
        SyncKind::Episodes => "episodes",
        SyncKind::Books => "books",
        SyncKind::Medias => "medias",
        SyncKind::Ratings => "ratings",
        SyncKind::Channels => "channels",
        SyncKind::Deleted => return None,
    })
}

/// Whether the copy at `path` is of an older version: opening it brings it to
/// [`SCHEMA_VERSION`] first, which can take a while on a large copy (a migration may
/// read every media). For the app to say so before it opens the copy; false when there
/// is no copy yet (a new one is created at once) or it cannot be read (opening it
/// tells why). Reads one number, without changing the file.
pub fn needs_update(path: &Path) -> bool {
    use rusqlite::OpenFlags;
    if !path.is_file() {
        return false;
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let Ok(conn) = Connection::open_with_flags(path, flags) else {
        return false;
    };
    let version = conn.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0));
    version.is_ok_and(|version| version > 0 && (version as usize) < SCHEMA_VERSION)
}

/// Brings a database to [`SCHEMA_VERSION`].
fn migrate(conn: &mut Connection) -> Result<()> {
    let version: i64 = conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(storage)?;
    let version = usize::try_from(version).map_err(storage)?;
    if version > SCHEMA_VERSION {
        return Err(storage(format!(
            "schema version {version} is newer than this app's {SCHEMA_VERSION}"
        )));
    }
    for (index, sql) in MIGRATIONS.iter().enumerate().skip(version) {
        let mut run = || -> rusqlite::Result<()> {
            let tx = conn.transaction()?;
            tx.execute_batch(sql)?;
            tx.pragma_update(None, "user_version", (index + 1) as i64)?;
            tx.commit()
        };
        run().map_err(storage)?;
    }
    Ok(())
}

fn configure(conn: &Connection) -> rusqlite::Result<()> {
    conn.busy_timeout(std::time::Duration::from_secs(10))?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(
        None,
        "synchronous",
        if cfg!(test) { "OFF" } else { "NORMAL" },
    )?;
    conn.pragma_update(None, "foreign_keys", "OFF")?;
    Ok(())
}

/// How many connections read the copy: a slow read (a count over a large library) does
/// not hold up the others.
const READERS: usize = 3;

/// A connection of the store, `None` once closed.
type Conn = Mutex<Option<Connection>>;

/// [`MirrorStore`] on a SQLite file. Writes go through one connection and reads
/// through [`READERS`] others, so reads are held up neither by a sync nor by one
/// another (WAL mode). Their blocking work runs on the tokio runtime the store was
/// opened in, so it can be awaited from any executor. [`MirrorStore::close`] closes
/// every connection (`None` then), each under its lock: a call under way ends first,
/// every later one fails, and the files can be deleted. Clones share it, closed or not.
#[derive(Clone)]
pub struct SqliteStore {
    writer: Arc<[Conn]>,
    readers: Arc<[Conn]>,
    /// The reader a read waits for when every reader is busy, in turn.
    next_reader: Arc<AtomicUsize>,
    runtime: Option<tokio::runtime::Handle>,
    /// What [`MirrorStore::set_hidden_places`] gave, by library.
    places: Arc<Mutex<HashMap<String, Arc<Vec<HiddenPlace>>>>>,
}

/// A call of a closed [`SqliteStore`].
fn closed() -> Error {
    storage("the copy is closed")
}

impl std::fmt::Debug for SqliteStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SqliteStore").finish_non_exhaustive()
    }
}

/// The first of `conns` free, locked; when none is, the next in turn, once free.
fn lock_any<'a>(conns: &'a [Conn], next: &AtomicUsize) -> MutexGuard<'a, Option<Connection>> {
    for conn in conns {
        match conn.try_lock() {
            Ok(guard) => return guard,
            Err(TryLockError::Poisoned(poisoned)) => return poisoned.into_inner(),
            Err(TryLockError::WouldBlock) => {}
        }
    }
    let index = next.fetch_add(1, Ordering::Relaxed) % conns.len();
    conns[index].lock().unwrap_or_else(PoisonError::into_inner)
}

impl SqliteStore {
    /// Where the medias of a library whose record says it were taken.
    fn places(&self, library: &str) -> Arc<Vec<HiddenPlace>> {
        let held = self.places.lock().unwrap_or_else(PoisonError::into_inner);
        held.get(library).cloned().unwrap_or_default()
    }

    /// Opens (or creates) the database at `path`, with its folder, and migrates it.
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(storage)?;
        }
        let mut writer = Connection::open(path).map_err(storage)?;
        configure(&writer).map_err(storage)?;
        migrate(&mut writer)?;
        let readers = (0..READERS)
            .map(|_| {
                let reader = Connection::open(path).map_err(storage)?;
                reader
                    .busy_timeout(std::time::Duration::from_secs(10))
                    .map_err(storage)?;
                Ok(Mutex::new(Some(reader)))
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(SqliteStore {
            writer: Arc::new([Mutex::new(Some(writer))]),
            readers: readers.into(),
            next_reader: Arc::default(),
            runtime: tokio::runtime::Handle::try_current().ok(),
            places: Arc::default(),
        })
    }

    /// A database in memory, for tests: one connection for the writes and the reads
    /// (another connection would open another database).
    pub fn open_in_memory() -> Result<Self> {
        let mut conn = Connection::open_in_memory().map_err(storage)?;
        migrate(&mut conn)?;
        let conn: Arc<[Conn]> = Arc::new([Mutex::new(Some(conn))]);
        Ok(SqliteStore {
            writer: conn.clone(),
            readers: conn,
            next_reader: Arc::default(),
            runtime: tokio::runtime::Handle::try_current().ok(),
            places: Arc::default(),
        })
    }

    /// Runs `f` on one of `conns` ([`lock_any`]) on the blocking threads of the store's
    /// runtime, under its lock: closing waits for it.
    async fn run<T: Send + 'static>(
        &self,
        conns: &Arc<[Conn]>,
        f: impl FnOnce(&mut Connection) -> rusqlite::Result<T> + Send + 'static,
    ) -> Result<T> {
        let (conns, next) = (conns.clone(), self.next_reader.clone());
        super::runtime::blocking(self.runtime.as_ref(), move || {
            let mut conn = lock_any(&conns, &next);
            f(conn.as_mut().ok_or_else(closed)?).map_err(storage)
        })
        .await
        .map_err(storage)?
    }

    /// Closes every connection, each under its lock: the call under way on it ends
    /// first.
    async fn close_connections(&self) {
        let (writer, readers) = (self.writer.clone(), self.readers.clone());
        let _ = super::runtime::blocking(self.runtime.as_ref(), move || {
            for conn in writer.iter().chain(readers.iter()) {
                // Dropped under the lock: a close called meanwhile from a clone waits
                // until SQLite has closed it (a WAL checkpoint touches the files).
                let mut open = conn.lock().unwrap_or_else(PoisonError::into_inner);
                drop(open.take());
            }
        })
        .await;
    }

    async fn write<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Transaction<'_>) -> rusqlite::Result<T> + Send + 'static,
    ) -> Result<T> {
        self.run(&self.writer, move |conn| {
            let tx = conn.transaction()?;
            let value = f(&tx)?;
            tx.commit()?;
            Ok(value)
        })
        .await
    }

    async fn read<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Connection) -> rusqlite::Result<T> + Send + 'static,
    ) -> Result<T> {
        self.run(&self.readers, move |conn| f(conn)).await
    }
}

fn to_json<T: Serialize>(value: &T) -> rusqlite::Result<String> {
    serde_json::to_string(value).map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))
}

fn from_json<T: serde::de::DeserializeOwned>(text: &str) -> rusqlite::Result<T> {
    serde_json::from_str(text).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
    })
}

/// An item row: the shared columns, plus those of its table.
struct Row<'a> {
    id: &'a str,
    name: Option<&'a str>,
    modified: i64,
    data: String,
    extra: Vec<(&'static str, SqlValue)>,
}

/// What [`upsert`] did with an item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Upsert {
    Added,
    Updated,
    /// The stored one is newer: it only got the stamp.
    Kept,
}

/// Writes an item unless the stored one is newer or the same (a sync's pages overlap,
/// a repair sync reads everything again); the stored one then only gets the stamp, and
/// is not reported as updated. One with an older stamp is never newer: see
/// [`MirrorStore::apply`].
fn upsert(
    tx: &Transaction<'_>,
    table: &str,
    library: &str,
    generation: i64,
    row: Row<'_>,
) -> rusqlite::Result<Upsert> {
    let stored = tx
        .prepare_cached(&format!(
            "SELECT 1 FROM {table} WHERE library = ?1 AND id = ?2"
        ))?
        .exists(params![library, row.id])?;
    let mut columns = vec!["library", "id", "name", "modified", "gen", "data"];
    columns.extend(row.extra.iter().map(|(name, _)| *name));
    let placeholders: Vec<String> = (1..=columns.len()).map(|i| format!("?{i}")).collect();
    // The stamp only goes up: see `MirrorStore::apply`.
    let updates: Vec<String> = (columns[2..].iter())
        .map(|&c| match c {
            "gen" => format!("gen = MAX({table}.gen, excluded.gen)"),
            c => format!("{c} = excluded.{c}"),
        })
        .collect();
    let sql = format!(
        "INSERT INTO {table} ({}) VALUES ({}) ON CONFLICT(library, id) DO UPDATE SET {} \
         WHERE excluded.modified > {table}.modified \
         OR (excluded.data IS NOT {table}.data \
             AND (excluded.modified = {table}.modified OR excluded.gen > {table}.gen))",
        columns.join(", "),
        placeholders.join(", "),
        updates.join(", ")
    );
    let mut values: Vec<SqlValue> = vec![
        SqlValue::Text(library.to_owned()),
        SqlValue::Text(row.id.to_owned()),
        row.name
            .map_or(SqlValue::Null, |n| SqlValue::Text(n.to_owned())),
        SqlValue::Integer(row.modified),
        SqlValue::Integer(generation),
        SqlValue::Text(row.data),
    ];
    values.extend(row.extra.into_iter().map(|(_, value)| value));
    let written = tx.prepare_cached(&sql)?.execute(params_from_iter(values))? > 0;
    if !written {
        tx.prepare_cached(&format!(
            "UPDATE {table} SET gen = MAX(gen, ?1) WHERE library = ?2 AND id = ?3"
        ))?
        .execute(params![generation, library, row.id])?;
        return Ok(Upsert::Kept);
    }
    Ok(if stored {
        Upsert::Updated
    } else {
        Upsert::Added
    })
}

/// Notes what an upsert of `id` did in `written`.
fn note(written: &mut Written, kind: SyncKind, id: &str, upsert: Upsert) {
    let set = match upsert {
        Upsert::Added => &mut written.entry(kind).or_default().added,
        Upsert::Updated => &mut written.entry(kind).or_default().updated,
        Upsert::Kept => return,
    };
    set.insert(id.to_owned());
}

fn int(value: Option<i64>) -> SqlValue {
    value.map_or(SqlValue::Null, SqlValue::Integer)
}

fn u64_value(value: Option<u64>) -> SqlValue {
    value
        .and_then(|v| i64::try_from(v).ok())
        .map_or(SqlValue::Null, SqlValue::Integer)
}

fn delete_media_links(tx: &Transaction<'_>, library: &str, media: &str) -> rusqlite::Result<()> {
    for link in MEDIA_LINK_TABLES {
        tx.prepare_cached(&format!(
            "DELETE FROM {link} WHERE library = ?1 AND media = ?2"
        ))?
        .execute(params![library, media])?;
    }
    Ok(())
}

/// Whether the library is in the mirror. Writes for a library that is not are dropped:
/// a sync still running when its library was removed must not bring its rows back.
/// Checked in the writing transaction, so a removal and a write cannot interleave.
fn library_stored(tx: &Transaction<'_>, library: &str) -> rusqlite::Result<bool> {
    tx.prepare_cached("SELECT 1 FROM libraries WHERE id = ?1")?
        .exists([library])
}

fn write_media(
    tx: &Transaction<'_>,
    library: &str,
    generation: i64,
    media: &MediaItem,
) -> rusqlite::Result<Upsert> {
    let item = &media.item;
    let written = upsert(
        tx,
        "medias",
        library,
        generation,
        Row {
            id: &item.id,
            name: Some(&item.name),
            modified: item.modified.unwrap_or(0),
            data: to_json(media)?,
            extra: vec![
                ("type", SqlValue::Text(item.kind.to_string())),
                ("created", int(item.created)),
                ("added", int(item.added)),
                (
                    "rating",
                    item.rating
                        .map_or(SqlValue::Null, |r| SqlValue::Real(r.into())),
                ),
                ("size", u64_value(item.size)),
                ("lat", item.lat.map_or(SqlValue::Null, SqlValue::Real)),
                ("long", item.long.map_or(SqlValue::Null, SqlValue::Real)),
                (
                    "description",
                    (item.description.clone()).map_or(SqlValue::Null, SqlValue::Text),
                ),
                ("duration", u64_value(item.duration.map(|d| d as u64))),
                ("shape", int(crate::library::stored_shape(item))),
                (
                    "vcodecs",
                    (item.vcodecs.as_ref().filter(|codecs| !codecs.is_empty()))
                        .map_or(SqlValue::Null, |codecs| SqlValue::Text(codecs.join(","))),
                ),
                (
                    "origin_id",
                    (item.origin.as_ref())
                        .map_or(SqlValue::Null, |origin| SqlValue::Text(origin.id.clone())),
                ),
            ],
        },
    )?;
    if written == Upsert::Kept {
        return Ok(written);
    }
    delete_media_links(tx, library, &item.id)?;
    let Some(relations) = &media.relations else {
        return Ok(written);
    };
    for tag in relations.tags.iter().flatten() {
        tx.prepare_cached(
            "INSERT INTO media_tags (library, media, tag, conf) VALUES (?1, ?2, ?3, ?4)",
        )?
        .execute(params![library, item.id, tag.id, tag.conf])?;
    }
    for person in relations.people.iter().flatten() {
        tx.prepare_cached(
            "INSERT INTO media_people (library, media, person, conf) VALUES (?1, ?2, ?3, ?4)",
        )?
        .execute(params![library, item.id, person.id, person.conf])?;
    }
    for serie in relations.series.iter().flatten() {
        tx.prepare_cached(
            "INSERT INTO media_series (library, media, serie, season, episode, episode_to) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )?
        .execute(params![
            library,
            item.id,
            serie.id,
            serie.season,
            serie.episode,
            serie.episode_to
        ])?;
    }
    for movie in relations.movies.iter().flatten() {
        tx.prepare_cached("INSERT INTO media_movies (library, media, movie) VALUES (?1, ?2, ?3)")?
            .execute(params![library, item.id, movie])?;
    }
    for book in relations.books.iter().flatten() {
        tx.prepare_cached("INSERT INTO media_books (library, media, book) VALUES (?1, ?2, ?3)")?
            .execute(params![library, item.id, book])?;
    }
    Ok(written)
}

/// An item with relations whose new version has none (a live event) keeps the stored
/// ones.
fn keep_relations<T: Serialize + serde::de::DeserializeOwned>(
    tx: &Transaction<'_>,
    table: &str,
    library: &str,
    id: &str,
    item: &mut ItemWithRelations<T>,
) -> rusqlite::Result<()> {
    if item.relations.is_some() {
        return Ok(());
    }
    let stored: Option<String> = tx
        .prepare_cached(&format!(
            "SELECT data FROM {table} WHERE library = ?1 AND id = ?2"
        ))?
        .query_row(params![library, id], |row| row.get(0))
        .optional()?;
    if let Some(stored) = stored {
        let value: serde_json::Value = from_json(&stored)?;
        if let Some(relations) = value.get("relations") {
            item.relations = serde_json::from_value(relations.clone()).ok();
        }
    }
    Ok(())
}

/// Removes an item, unless it was modified after `date`.
fn remove(
    tx: &Transaction<'_>,
    library: &str,
    kind: SyncKind,
    id: &str,
    date: Option<i64>,
) -> rusqlite::Result<bool> {
    let Some(table) = table(kind) else {
        return Ok(false);
    };
    let removed = tx
        .prepare_cached(&format!(
            "DELETE FROM {table} WHERE library = ?1 AND id = ?2 AND modified <= ?3"
        ))?
        .execute(params![library, id, date.unwrap_or(i64::MAX)])?;
    if removed > 0 && kind == SyncKind::Medias {
        delete_media_links(tx, library, id)?;
    }
    Ok(removed > 0)
}

/// Removes the episodes of a series the copy has no more: the server deletes them with
/// it, and tells nothing of them.
fn remove_episodes(
    tx: &Transaction<'_>,
    library: &str,
    serie: &str,
    written: &mut Written,
) -> rusqlite::Result<()> {
    let removed: Vec<String> = tx
        .prepare_cached(
            "DELETE FROM episodes WHERE library = ?1 AND serie = ?2 AND NOT EXISTS \
             (SELECT 1 FROM series WHERE library = ?1 AND id = ?2) RETURNING id",
        )?
        .query_map(params![library, serie], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    if !removed.is_empty() {
        written
            .entry(SyncKind::Episodes)
            .or_default()
            .merge(ItemIds {
                removed: removed.into_iter().collect(),
                ..ItemIds::default()
            });
    }
    Ok(())
}

fn apply_changes(
    tx: &Transaction<'_>,
    library: &str,
    generation: i64,
    changes: Changes,
) -> rusqlite::Result<Written> {
    let mut written = Written::new();
    // Generation 0: the moved ones keep their stamp.
    let moved = changes.moved_tags.iter().map(|tag| (tag, 0));
    for (tag, generation) in (changes.tags.iter().map(|tag| (tag, generation))).chain(moved) {
        let done = upsert(
            tx,
            "tags",
            library,
            generation,
            Row {
                id: &tag.id,
                name: Some(&tag.name),
                modified: tag.modified as i64,
                data: to_json(tag)?,
                extra: vec![(
                    "parent",
                    tag.parent.clone().map_or(SqlValue::Null, SqlValue::Text),
                )],
            },
        )?;
        note(&mut written, SyncKind::Tags, &tag.id, done);
    }
    for person in &changes.people {
        let done = upsert(
            tx,
            "people",
            library,
            generation,
            Row {
                id: &person.id,
                name: Some(&person.name),
                modified: person.modified as i64,
                data: to_json(person)?,
                extra: Vec::new(),
            },
        )?;
        note(&mut written, SyncKind::People, &person.id, done);
    }
    for mut serie in changes.series {
        let id = serie.item.id.clone();
        keep_relations(tx, "series", library, &id, &mut serie)?;
        let done = upsert(
            tx,
            "series",
            library,
            generation,
            Row {
                id: &serie.item.id,
                name: Some(&serie.item.name),
                modified: serie.item.modified as i64,
                data: to_json(&serie)?,
                extra: Vec::new(),
            },
        )?;
        note(&mut written, SyncKind::Series, &id, done);
    }
    for mut movie in changes.movies {
        let id = movie.item.id.clone();
        keep_relations(tx, "movies", library, &id, &mut movie)?;
        let done = upsert(
            tx,
            "movies",
            library,
            generation,
            Row {
                id: &movie.item.id,
                name: Some(&movie.item.name),
                modified: movie.item.modified as i64,
                data: to_json(&movie)?,
                extra: Vec::new(),
            },
        )?;
        note(&mut written, SyncKind::Movies, &id, done);
    }
    for episode in &changes.episodes {
        let id = episode.id();
        let done = upsert(
            tx,
            "episodes",
            library,
            generation,
            Row {
                id: &id,
                name: episode.name.as_deref(),
                modified: episode.modified as i64,
                data: to_json(episode)?,
                extra: vec![
                    ("serie", SqlValue::Text(episode.serie.clone())),
                    ("season", SqlValue::Integer(episode.season.into())),
                    ("number", SqlValue::Integer(episode.number.into())),
                ],
            },
        )?;
        note(&mut written, SyncKind::Episodes, &id, done);
    }
    for mut book in changes.books {
        let id = book.item.id.clone();
        keep_relations(tx, "books", library, &id, &mut book)?;
        let done = upsert(
            tx,
            "books",
            library,
            generation,
            Row {
                id: &book.item.id,
                name: Some(&book.item.name),
                modified: book.item.modified as i64,
                data: to_json(&book)?,
                extra: Vec::new(),
            },
        )?;
        note(&mut written, SyncKind::Books, &id, done);
    }
    for media in &changes.medias {
        let done = write_media(tx, library, generation, media)?;
        note(&mut written, SyncKind::Medias, &media.item.id, done);
    }
    for rating in &changes.ratings {
        let done = upsert(
            tx,
            "ratings",
            library,
            generation,
            Row {
                id: &rating.id,
                name: None,
                modified: rating.modified,
                data: to_json(rating)?,
                extra: Vec::new(),
            },
        )?;
        note(&mut written, SyncKind::Ratings, &rating.id, done);
        note_rated(&mut written, &rating.id, done);
    }
    for channel in &changes.channels {
        let done = upsert(
            tx,
            "channels",
            library,
            generation,
            Row {
                id: &channel.id,
                name: Some(&channel.name),
                modified: channel.modified.unwrap_or(0),
                data: to_json(channel)?,
                extra: Vec::new(),
            },
        )?;
        note(&mut written, SyncKind::Channels, &channel.id, done);
    }
    for removal in &changes.removed {
        let removed = remove(tx, library, removal.kind, &removal.id, removal.date)?;
        if removal.kind == SyncKind::Series {
            remove_episodes(tx, library, &removal.id, &mut written)?;
        }
        if removed {
            written.entry(removal.kind).or_default().merge(ItemIds {
                removed: [removal.id.clone()].into(),
                ..ItemIds::default()
            });
            if removal.kind == SyncKind::Ratings {
                note_rated(&mut written, &removal.id, Upsert::Updated);
            }
        }
    }
    written.retain(|_, ids| !ids.is_empty());
    Ok(written)
}

/// A rating written (`upsert`) or removed changes its movie, show or book for whoever
/// shows it: noted as an update of it too.
fn note_rated(written: &mut Written, key: &str, upsert: Upsert) {
    if matches!(upsert, Upsert::Kept) {
        return;
    }
    if let Some((kind, title)) = TitleRating::parse_key(key) {
        note(written, kind, title, Upsert::Updated);
    }
}

fn remove_library_data(tx: &Transaction<'_>, library: &str) -> rusqlite::Result<()> {
    let tables = [
        "medias", "tags", "people", "series", "movies", "episodes", "books", "ratings", "channels",
    ];
    for table in tables.iter().chain(MEDIA_LINK_TABLES.iter()) {
        tx.execute(
            &format!("DELETE FROM {table} WHERE library = ?1"),
            [library],
        )?;
    }
    tx.execute("DELETE FROM sync_state WHERE library = ?1", [library])?;
    tx.execute("DELETE FROM actions WHERE library = ?1", [library])?;
    tx.execute("DELETE FROM thumbs WHERE library = ?1", [library])?;
    tx.execute("DELETE FROM photo_backups WHERE library = ?1", [library])?;
    tx.execute("DELETE FROM backup_photos WHERE library = ?1", [library])?;
    Ok(())
}

/// The column a media sort orders by.
fn sort_column(sort: &RsSort) -> &'static str {
    match sort {
        RsSort::Modified => "m.modified",
        RsSort::Added => "m.added",
        RsSort::Created => "m.created",
        RsSort::Rating => "m.rating",
        RsSort::Name => "m.name",
        RsSort::Size => "m.size",
        // As on the server: a media without a duration is as one of 0, so a page key
        // goes past both. Its index is on this very expression (migration 12).
        RsSort::Duration => "IFNULL(m.duration, 0)",
    }
}

/// `WHERE` and its parameters for a media query, like the server's: tags include
/// their child tags and are looked for on the media and on its people (`people_tags`),
/// several tags, people or series must all match, types any. `places`: where the medias
/// whose record says it were taken.
fn media_where(
    library: &str,
    query: &MediaQuery,
    places: &[HiddenPlace],
    with_page_key: bool,
) -> (String, Vec<SqlValue>) {
    let mut clauses = vec!["m.library = ?".to_owned()];
    let mut values = vec![SqlValue::Text(library.to_owned())];
    let text = |s: &str| SqlValue::Text(s.to_owned());

    if !query.types.is_empty() {
        let marks = vec!["?"; query.types.len()].join(", ");
        clauses.push(format!("m.type IN ({marks})"));
        values.extend(query.types.iter().map(|t| SqlValue::Text(t.to_string())));
    }
    // A tag left out leaves out exactly what it would find asked.
    let asked = query.tags.iter().map(|tag| (tag, "IN"));
    let left_out = query.excluded_tags.iter().map(|tag| (tag, "NOT IN"));
    for (tag, is_in) in asked.chain(left_out) {
        // A person's tags have no confidence: the filter's is for the medias' own.
        let conf = if query.tags_confidence.is_some() {
            " AND IFNULL(conf, 100) >= ?"
        } else {
            ""
        };
        clauses.push(format!(
            "m.id {is_in} (WITH RECURSIVE sub(id) AS (SELECT ? UNION SELECT t.id FROM tags t JOIN sub \
             ON t.parent = sub.id WHERE t.library = ?) \
             SELECT media FROM media_tags WHERE library = ? AND tag IN (SELECT id FROM sub){conf} \
             UNION ALL \
             SELECT media FROM media_people WHERE library = ? AND person IN (\
             SELECT person FROM people_tags WHERE library = ? AND tag IN (SELECT id FROM sub)))"
        ));
        values.extend([text(tag), text(library), text(library)]);
        if let Some(conf) = query.tags_confidence {
            values.push(SqlValue::Integer(conf.into()));
        }
        values.extend([text(library), text(library)]);
    }
    for person in &query.people {
        clauses.push(
            "m.id IN (SELECT media FROM media_people WHERE library = ? AND person = ?)".to_owned(),
        );
        values.extend([text(library), text(person)]);
    }
    for serie in &query.series {
        // `id`, `id|season` or `id|season|episode`.
        let mut parts = serie.split('|');
        let id = parts.next().unwrap_or_default();
        let mut clause =
            "m.id IN (SELECT media FROM media_series WHERE library = ? AND serie = ?".to_owned();
        values.extend([text(library), text(id)]);
        if let Some(season) = parts.next().and_then(|p| p.parse::<i64>().ok()) {
            clause.push_str(" AND season = ?");
            values.push(SqlValue::Integer(season));
        }
        if let Some(episode) = parts.next().and_then(|p| p.parse::<i64>().ok()) {
            // A file covering several episodes (`episode` to `episode_to`) matches each
            // of them, as on the server.
            clause.push_str(" AND (episode = ? OR (episode <= ? AND episode_to >= ?))");
            values.extend(std::iter::repeat_n(SqlValue::Integer(episode), 3));
        }
        clause.push(')');
        clauses.push(clause);
    }
    if let Some(movie) = &query.movie {
        clauses.push(
            "m.id IN (SELECT media FROM media_movies WHERE library = ? AND movie = ?)".to_owned(),
        );
        values.extend([text(library), text(movie)]);
    }
    if let Some(book) = &query.book {
        clauses.push(
            "m.id IN (SELECT media FROM media_books WHERE library = ? AND book = ?)".to_owned(),
        );
        values.extend([text(library), text(book)]);
    }
    let mut compare = |column: &str, op: &str, value: Option<i64>| {
        if let Some(value) = value {
            clauses.push(format!("{column} {op} ?"));
            values.push(SqlValue::Integer(value));
        }
    };
    compare("m.added", "<", query.added_before);
    compare("m.added", ">", query.added_after);
    compare("m.created", "<", query.created_before);
    compare("m.created", ">", query.created_after);
    compare("m.modified", "<", query.modified_before);
    compare("m.modified", ">", query.modified_after);
    // `before` and `after` apply to the sort's date, or to `modified`.
    let dated = match query.sort {
        RsSort::Added | RsSort::Created | RsSort::Modified => sort_column(&query.sort),
        _ => "m.modified",
    };
    compare(dated, "<", query.before);
    compare(dated, ">", query.after);
    compare(
        "m.size",
        ">=",
        query.min_size.and_then(|v| i64::try_from(v).ok()),
    );
    compare(
        "m.size",
        "<=",
        query.max_size.and_then(|v| i64::try_from(v).ok()),
    );

    if let Some(rating) = query.min_rating {
        clauses.push("m.rating >= ?".to_owned());
        values.push(SqlValue::Real(rating.into()));
    }
    if let Some(rating) = query.max_rating {
        clauses.push("m.rating <= ?".to_owned());
        values.push(SqlValue::Real(rating.into()));
    }
    // Text and duration: the ids from their own index (migration 9), which holds the
    // id. Testing the rows themselves would read each row of the library in the
    // order's index, and its JSON on the way to the columns stored after it.
    if let Some(search) = &query.text {
        clauses.push(
            "m.id IN (SELECT t.id FROM medias t WHERE t.library = ? \
             AND (t.name LIKE ? OR t.description LIKE ?))"
                .to_owned(),
        );
        let pattern = format!("%{search}%");
        values.extend([text(library), text(&pattern), text(&pattern)]);
    }
    let min_duration = query.min_duration.and_then(|v| i64::try_from(v).ok());
    let max_duration = query.max_duration.and_then(|v| i64::try_from(v).ok());
    if min_duration.is_some() || max_duration.is_some() {
        let mut clause =
            "m.id IN (SELECT d.id FROM medias d WHERE d.library = ? AND d.duration IS NOT NULL"
                .to_owned();
        values.push(text(library));
        if let Some(min) = min_duration {
            clause.push_str(" AND d.duration > ?");
            values.push(SqlValue::Integer(min));
        }
        if let Some(max) = max_duration {
            clause.push_str(" AND d.duration < ?");
            values.push(SqlValue::Integer(max));
        }
        clause.push(')');
        clauses.push(clause);
    }
    // One of the media's codecs, whole and whatever its case, as the server's. The server
    // takes one spelling; here the others of the same codec are found with it.
    if let Some(codec) = &query.vcodec {
        let one = [codec.trim()];
        let spellings = crate::library::video_codec(codec).map_or(&one[..], |(_, all)| *all);
        let either =
            vec!["instr(',' || lower(v.vcodecs) || ',', ',' || ? || ',') > 0"; spellings.len()];
        clauses.push(format!(
            "m.id IN (SELECT v.id FROM medias v WHERE v.library = ? AND v.vcodecs IS NOT NULL \
             AND ({}))",
            either.join(" OR ")
        ));
        values.push(text(library));
        values.extend((spellings.iter()).map(|spelling| text(&spelling.to_ascii_lowercase())));
    }
    // `[west, south, east, north]`; a west past east crosses the 180th meridian. An area
    // with a value that is not a finite number holds nothing (the server refuses it).
    if query.gps_square.iter().any(|value| !value.is_finite()) {
        clauses.push("0".to_owned());
    } else if let [west, south, east, north] = query.gps_square[..] {
        // `m.long IS NOT NULL` lets SQLite read the index of the medias with a position.
        let long = match west <= east {
            true => "m.long BETWEEN ? AND ?",
            false => "m.long IS NOT NULL AND (m.long >= ? OR m.long <= ?)",
        };
        let area = format!("m.lat BETWEEN ? AND ? AND {long}");
        values.extend([south, north, west, east].map(SqlValue::Real));
        let hidden: Vec<&str> = (places.iter())
            .filter(|place| {
                let inside = match west <= east {
                    true => (west..=east).contains(&place.long),
                    false => place.long >= west || place.long <= east,
                };
                inside && (south..=north).contains(&place.lat)
            })
            .map(|place| place.media.as_str())
            .collect();
        if hidden.is_empty() {
            clauses.push(area);
        } else {
            clauses.push(format!(
                "(({area}) OR (m.lat IS NULL AND m.id IN (SELECT value FROM json_each(?))))"
            ));
            values.push(SqlValue::Text(serde_json::json!(hidden).to_string()));
        }
    }
    if let Some(key) = &query.uploadkey {
        clauses.push("json_extract(m.data, '$.uploadkey') = ?".to_owned());
        values.push(text(key));
    }
    // The server's keyset key, `<sort value>|<id>`, for the date and size sorts.
    if with_page_key
        && let Some((value, id)) = query.page_key.as_deref().and_then(|k| k.split_once('|'))
        && let Ok(value) = value.parse::<i64>()
        && !matches!(query.sort, RsSort::Name | RsSort::Rating)
    {
        let op = if query.order == SqlOrder::DESC {
            "<"
        } else {
            ">"
        };
        let column = sort_column(&query.sort);
        clauses.push(format!(
            "({column} {op} ? OR ({column} = ? AND m.id {op} ?))"
        ));
        values.extend([SqlValue::Integer(value), SqlValue::Integer(value), text(id)]);
    }
    (format!("WHERE {}", clauses.join(" AND ")), values)
}

fn media_order(query: &MediaQuery) -> String {
    let order = if query.order == SqlOrder::ASC {
        "ASC"
    } else {
        "DESC"
    };
    let column = sort_column(&query.sort);
    let collate = if query.sort == RsSort::Name {
        " COLLATE NOCASE"
    } else {
        ""
    };
    if query.sort == RsSort::Rating {
        format!("ORDER BY {column} {order}, m.added DESC, m.id {order}")
    } else {
        format!("ORDER BY {column}{collate} {order}, m.id {order}")
    }
}

/// The SQL and parameters of a page of medias: `query.limit` medias from `offset`.
fn medias_sql(
    library: &str,
    query: &MediaQuery,
    places: &[HiddenPlace],
    offset: usize,
) -> (String, Vec<SqlValue>) {
    let (filter, mut values) = media_where(library, query, places, true);
    let limit = query
        .limit
        .and_then(|l| i64::try_from(l).ok())
        .unwrap_or(-1);
    values.push(SqlValue::Integer(limit));
    values.push(SqlValue::Integer(i64::try_from(offset).unwrap_or(i64::MAX)));
    let sql = format!(
        "SELECT m.data FROM medias m {filter} {} LIMIT ? OFFSET ?",
        media_order(query)
    );
    (sql, values)
}

fn read_medias(
    conn: &Connection,
    library: &str,
    query: &MediaQuery,
    places: &[HiddenPlace],
    offset: usize,
) -> rusqlite::Result<Vec<MediaItem>> {
    let (sql, values) = medias_sql(library, query, places, offset);
    let mut statement = conn.prepare_cached(&sql)?;
    let rows = statement.query_map(params_from_iter(values), |row| row.get::<_, String>(0))?;
    rows.map(|data| from_json(&data?)).collect()
}

/// The medias of each person, from the index `media_people_person` alone. A media may
/// name a person more than once.
const PEOPLE_MEDIA_COUNTS: &str =
    "SELECT person, COUNT(DISTINCT media) FROM media_people WHERE library = ?1 GROUP BY person";

/// [`MirrorStore::people_media_counts`] on a connection.
fn people_media_counts(
    conn: &Connection,
    library: &str,
) -> rusqlite::Result<BTreeMap<String, u64>> {
    let mut statement = conn.prepare_cached(PEOPLE_MEDIA_COUNTS)?;
    let rows = statement.query_map([library], |row| {
        Ok((row.get(0)?, row.get::<_, i64>(1)?.max(0) as u64))
    })?;
    rows.collect()
}

/// [`MirrorStore::media_geo`] on a connection.
fn read_media_geo(
    conn: &Connection,
    library: &str,
    query: &MediaQuery,
    places: &[HiddenPlace],
    cell: f64,
) -> rusqlite::Result<Vec<MediaGeoCell>> {
    let (filter, filtered) = media_where(library, query, places, false);
    // A place the copy has is the last one known: the user's, not sent yet.
    let (hidden, join, lat, long) = match places.is_empty() {
        true => ("", "", "m.lat", "m.long"),
        false => (
            "WITH hidden(id, lat, long) AS MATERIALIZED (SELECT json_extract(value, '$[0]'), \
             json_extract(value, '$[1]'), json_extract(value, '$[2]') FROM json_each(?)) ",
            "LEFT JOIN hidden h ON h.id = m.id",
            "IFNULL(m.lat, h.lat)",
            "IFNULL(m.long, h.long)",
        ),
    };
    let mut values = Vec::new();
    if !places.is_empty() {
        let places = (places.iter()).map(|p| serde_json::json!([p.media, p.lat, p.long]));
        let places = serde_json::Value::Array(places.collect());
        values.push(SqlValue::Text(places.to_string()));
    }
    values.extend(filtered);
    // The last cell of each axis also holds latitude 90 and longitude 180, and a
    // position outside the world goes to the cell at its edge, as on the server.
    let last_lat = ((180.0 / cell).ceil() as i64 - 1).max(0);
    let last_long = ((360.0 / cell).ceil() as i64 - 1).max(0);
    values.extend([
        SqlValue::Real(cell),
        SqlValue::Integer(last_lat),
        SqlValue::Real(cell),
        SqlValue::Integer(last_long),
    ]);
    // A media with neither date comes after every dated one.
    let sql = format!(
        "{hidden}SELECT AVG({lat}), AVG({long}), COUNT(*), m.id, \
         MAX(COALESCE(m.created, m.added, {min})) \
         FROM medias m {join} {filter} AND {lat} IS NOT NULL AND {long} IS NOT NULL \
         GROUP BY MIN(MAX(CAST(({lat} + 90.0) / ? AS INTEGER), 0), ?), \
         MIN(MAX(CAST(({long} + 180.0) / ? AS INTEGER), 0), ?) \
         ORDER BY COUNT(*) DESC LIMIT {MEDIA_GEO_MAX_CELLS}",
        min = i64::MIN,
    );
    let mut statement = conn.prepare_cached(&sql)?;
    let rows = statement.query_map(params_from_iter(values), |row| {
        Ok(MediaGeoCell {
            lat: row.get(0)?,
            long: row.get(1)?,
            count: row.get::<_, i64>(2)?.max(0) as u64,
            media: row.get(3)?,
        })
    })?;
    rows.collect()
}

/// [`MirrorStore::media_dates`] on a connection.
fn read_media_dates(
    conn: &Connection,
    library: &str,
    query: &MediaQuery,
    places: &[HiddenPlace],
) -> rusqlite::Result<Vec<Option<i64>>> {
    let (sql, values) = media_dates_sql(library, query, places);
    let mut statement = conn.prepare_cached(&sql)?;
    let rows = statement.query_map(params_from_iter(values), |row| row.get(0))?;
    rows.collect()
}

fn media_dates_sql(
    library: &str,
    query: &MediaQuery,
    places: &[HiddenPlace],
) -> (String, Vec<SqlValue>) {
    let (filter, values) = media_where(library, query, places, false);
    let sql = format!(
        "SELECT {} FROM medias m {filter} {}",
        sort_column(&query.sort),
        media_order(query)
    );
    (sql, values)
}

/// [`MirrorStore::media_shapes`] on a connection.
fn read_media_shapes(
    conn: &Connection,
    library: &str,
    query: &MediaQuery,
    places: &[HiddenPlace],
) -> rusqlite::Result<Vec<f32>> {
    let (sql, values) = media_shapes_sql(library, query, places);
    let mut statement = conn.prepare_cached(&sql)?;
    let rows = statement.query_map(params_from_iter(values), |row| {
        let kind = row.get_ref(1)?.as_str_or_null()?.unwrap_or_default();
        Ok(crate::library::shape_or_usual(row.get(0)?, kind))
    })?;
    rows.collect()
}

fn media_shapes_sql(
    library: &str,
    query: &MediaQuery,
    places: &[HiddenPlace],
) -> (String, Vec<SqlValue>) {
    let (filter, values) = media_where(library, query, places, false);
    let sql = format!(
        "SELECT m.shape, m.type FROM medias m {filter} {}",
        media_order(query)
    );
    (sql, values)
}

/// The lists of codecs a library's medias have, each once, from the index alone.
const VIDEO_CODECS: &str =
    "SELECT DISTINCT vcodecs FROM medias WHERE library = ?1 AND vcodecs IS NOT NULL";

/// [`MirrorStore::video_codecs`] on a connection.
fn read_video_codecs(conn: &Connection, library: &str) -> rusqlite::Result<BTreeSet<String>> {
    let mut statement = conn.prepare_cached(VIDEO_CODECS)?;
    let rows = statement.query_map([library], |row| row.get::<_, String>(0))?;
    let mut codecs = BTreeSet::new();
    for list in rows {
        codecs.extend(super::store::codecs_of(list?.split(',')));
    }
    Ok(codecs)
}

/// An action's status as stored: one being sent is pending again after a restart.
fn status_text(status: ActionStatus) -> &'static str {
    match status {
        ActionStatus::Failed => "failed",
        ActionStatus::Pending | ActionStatus::Sending => "pending",
    }
}

fn update_action(tx: &Transaction<'_>, action: &QueuedAction) -> rusqlite::Result<()> {
    tx.prepare_cached(
        "UPDATE actions SET status = ?1, attempts = ?2, attempted = ?3, error = ?4, undo = ?5          WHERE id = ?6",
    )?
    .execute(params![
        status_text(action.status),
        action.attempts,
        action.attempted,
        action.error,
        action.undo.as_ref().map(to_json).transpose()?,
        action.id
    ])?;
    Ok(())
}

fn thumb_record(row: &rusqlite::Row<'_>) -> rusqlite::Result<ThumbRecord> {
    Ok(ThumbRecord {
        library: row.get(0)?,
        media: row.get(1)?,
        size: row.get::<_, i64>(2)?.max(0) as u64,
        version: row.get(3)?,
    })
}

#[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
impl MirrorStore for SqliteStore {
    async fn libraries(&self) -> Result<Vec<ServerLibraryForRead>> {
        self.read(|conn| {
            let mut statement = conn.prepare("SELECT data FROM libraries ORDER BY position")?;
            let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
            rows.map(|data| from_json(&data?)).collect()
        })
        .await
    }

    async fn set_libraries(&self, libraries: Vec<ServerLibraryForRead>) -> Result<Vec<String>> {
        self.write(move |tx| {
            let existing: Vec<String> = {
                let mut statement = tx.prepare("SELECT id FROM libraries")?;
                let rows = statement.query_map([], |row| row.get(0))?;
                rows.collect::<rusqlite::Result<_>>()?
            };
            let removed: Vec<String> = existing
                .into_iter()
                .filter(|id| !libraries.iter().any(|l| &l.id == id))
                .collect();
            for id in &removed {
                remove_library_data(tx, id)?;
            }
            tx.execute("DELETE FROM libraries", [])?;
            for (position, library) in libraries.iter().enumerate() {
                tx.execute(
                    "INSERT INTO libraries (id, position, data) VALUES (?1, ?2, ?3)",
                    params![library.id, position as i64, to_json(library)?],
                )?;
            }
            Ok(removed)
        })
        .await
    }

    async fn put_library(&self, library: ServerLibraryForRead) -> Result<()> {
        self.write(move |tx| {
            tx.execute(
                "INSERT INTO libraries (id, position, data) VALUES (?1, \
                 (SELECT IFNULL(MAX(position), -1) + 1 FROM libraries), ?2) \
                 ON CONFLICT(id) DO UPDATE SET data = excluded.data",
                params![library.id, to_json(&library)?],
            )?;
            Ok(())
        })
        .await
    }

    async fn remove_library(&self, library: &str) -> Result<()> {
        let library = library.to_owned();
        self.write(move |tx| {
            remove_library_data(tx, &library)?;
            tx.execute("DELETE FROM libraries WHERE id = ?1", [&library])?;
            Ok(())
        })
        .await
    }

    async fn sync_state(&self, library: &str) -> Result<Option<SyncState>> {
        let library = library.to_owned();
        let text: Option<String> = self
            .read(move |conn| {
                conn.query_row(
                    "SELECT state FROM sync_state WHERE library = ?1",
                    [&library],
                    |row| row.get(0),
                )
                .optional()
            })
            .await?;
        // An unreadable state is a missing one: the next sync repairs the library.
        Ok(text.and_then(|text| serde_json::from_str(&text).ok()))
    }

    async fn set_sync_state(&self, library: &str, state: SyncState) -> Result<()> {
        let library = library.to_owned();
        self.write(move |tx| {
            if !library_stored(tx, &library)? {
                return Ok(());
            }
            tx.execute(
                "INSERT INTO sync_state (library, state) VALUES (?1, ?2) \
                 ON CONFLICT(library) DO UPDATE SET state = excluded.state",
                params![library, to_json(&state)?],
            )?;
            Ok(())
        })
        .await
    }

    async fn apply(&self, library: &str, generation: i64, changes: Changes) -> Result<Written> {
        let library = library.to_owned();
        self.write(move |tx| {
            if !library_stored(tx, &library)? {
                return Ok(Written::new());
            }
            apply_changes(tx, &library, generation, changes)
        })
        .await
    }

    async fn sweep(&self, library: &str, kind: SyncKind, generation: i64) -> Result<Vec<String>> {
        let Some(table) = table(kind) else {
            return Ok(Vec::new());
        };
        let library = library.to_owned();
        self.write(move |tx| {
            let ids: Vec<String> = {
                let mut statement = tx.prepare(&format!(
                    "SELECT id FROM {table} WHERE library = ?1 AND gen < ?2"
                ))?;
                let rows = statement.query_map(params![library, generation], |row| row.get(0))?;
                rows.collect::<rusqlite::Result<_>>()?
            };
            let mut removed = Vec::with_capacity(ids.len());
            for id in ids {
                if remove(tx, &library, kind, &id, None)? {
                    removed.push(id);
                }
            }
            Ok(removed)
        })
        .await
    }

    async fn medias(
        &self,
        library: &str,
        query: MediaQuery,
        offset: usize,
    ) -> Result<Vec<MediaItem>> {
        let library = library.to_owned();
        let places = self.places(&library);
        self.read(move |conn| read_medias(conn, &library, &query, &places, offset))
            .await
    }

    async fn count_medias(&self, library: &str, query: MediaQuery) -> Result<u64> {
        let library = library.to_owned();
        let places = self.places(&library);
        self.read(move |conn| {
            let (filter, values) = media_where(&library, &query, &places, false);
            let count: i64 = conn
                .prepare_cached(&format!("SELECT COUNT(*) FROM medias m {filter}"))?
                .query_row(params_from_iter(values), |row| row.get(0))?;
            Ok(count.max(0) as u64)
        })
        .await
    }

    async fn people_media_counts(&self, library: &str) -> Result<BTreeMap<String, u64>> {
        let library = library.to_owned();
        self.read(move |conn| people_media_counts(conn, &library))
            .await
    }

    async fn media_geo(
        &self,
        library: &str,
        query: MediaQuery,
        cell: f64,
    ) -> Result<Vec<MediaGeoCell>> {
        let cell = crate::library::media_geo_cell(cell)?;
        let library = library.to_owned();
        let places = self.places(&library);
        self.read(move |conn| read_media_geo(conn, &library, &query, &places, cell))
            .await
    }

    async fn media_dates(&self, library: &str, query: MediaQuery) -> Result<Vec<Option<i64>>> {
        let library = library.to_owned();
        let places = self.places(&library);
        self.read(move |conn| read_media_dates(conn, &library, &query, &places))
            .await
    }

    async fn media_shapes(&self, library: &str, query: MediaQuery) -> Result<Vec<f32>> {
        let library = library.to_owned();
        let places = self.places(&library);
        self.read(move |conn| read_media_shapes(conn, &library, &query, &places))
            .await
    }

    async fn video_codecs(&self, library: &str) -> Result<BTreeSet<String>> {
        let library = library.to_owned();
        self.read(move |conn| read_video_codecs(conn, &library))
            .await
    }

    async fn media_position(
        &self,
        library: &str,
        query: MediaQuery,
        id: &str,
    ) -> Result<Option<u64>> {
        let (library, id) = (library.to_owned(), id.to_owned());
        let places = self.places(&library);
        self.read(move |conn| {
            // Numbered in the order the pages read them.
            let (filter, mut values) = media_where(&library, &query, &places, false);
            values.push(SqlValue::Text(id));
            let sql = format!(
                "SELECT position FROM (SELECT m.id AS id, ROW_NUMBER() OVER ({}) - 1 AS position                  FROM medias m {filter}) WHERE id = ?",
                media_order(&query)
            );
            let position: Option<i64> = conn
                .prepare_cached(&sql)?
                .query_row(params_from_iter(values), |row| row.get(0))
                .optional()?;
            Ok(position.map(|p| p.max(0) as u64))
        })
        .await
    }

    async fn medias_matching(
        &self,
        library: &str,
        query: MediaQuery,
        ids: Vec<String>,
    ) -> Result<Vec<String>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let library = library.to_owned();
        let places = self.places(&library);
        self.read(move |conn| {
            let (filter, values) = media_where(&library, &query, &places, false);
            let mut found = Vec::new();
            // Well under SQLite's limit on bound values.
            for chunk in ids.chunks(500) {
                let marks = vec!["?"; chunk.len()].join(",");
                let sql = format!("SELECT m.id FROM medias m {filter} AND m.id IN ({marks})");
                let values = (values.iter().cloned())
                    .chain(chunk.iter().map(|id| SqlValue::Text(id.clone())));
                let mut statement = conn.prepare(&sql)?;
                let rows =
                    statement.query_map(params_from_iter(values), |row| row.get::<_, String>(0))?;
                for id in rows {
                    found.push(id?);
                }
            }
            Ok(found)
        })
        .await
    }

    async fn media(&self, library: &str, id: &str) -> Result<Option<MediaItem>> {
        let (library, id) = (library.to_owned(), id.to_owned());
        self.read(move |conn| {
            let data: Option<String> = conn
                .prepare_cached("SELECT data FROM medias WHERE library = ?1 AND id = ?2")?
                .query_row(params![library, id], |row| row.get(0))
                .optional()?;
            data.map(|data| from_json(&data)).transpose()
        })
        .await
    }

    async fn stamped_before(
        &self,
        library: &str,
        kind: SyncKind,
        ids: Vec<String>,
        generation: i64,
    ) -> Result<HashSet<String>> {
        let Some(table) = table(kind).filter(|_| !ids.is_empty()) else {
            return Ok(HashSet::new());
        };
        let library = library.to_owned();
        self.read(move |conn| {
            let mut statement = conn.prepare(&format!(
                "SELECT 1 FROM {table} WHERE library = ?1 AND id = ?2 AND gen < ?3"
            ))?;
            let mut found = HashSet::new();
            for id in ids {
                if statement.exists(params![library, id, generation])? {
                    found.insert(id);
                }
            }
            Ok(found)
        })
        .await
    }

    async fn items_by_id(
        &self,
        library: &str,
        kind: SyncKind,
        ids: Vec<String>,
    ) -> Result<Vec<serde_json::Value>> {
        let Some(table) = table(kind) else {
            return Ok(Vec::new());
        };
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let library = library.to_owned();
        self.read(move |conn| {
            let mut found = HashMap::with_capacity(ids.len());
            // Well under SQLite's limit on bound values.
            for chunk in ids.chunks(500) {
                let marks = vec!["?"; chunk.len()].join(",");
                let sql =
                    format!("SELECT id, data FROM {table} WHERE library = ? AND id IN ({marks})");
                let values = std::iter::once(&library).chain(chunk);
                let mut statement = conn.prepare(&sql)?;
                let rows = statement.query_map(params_from_iter(values), |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })?;
                for row in rows {
                    let (id, data) = row?;
                    found.insert(id, data);
                }
            }
            ids.iter()
                .filter_map(|id| found.remove(id))
                .map(|data| from_json(&data))
                .collect()
        })
        .await
    }

    async fn ids_with(
        &self,
        library: &str,
        kind: SyncKind,
        field: &'static str,
        value: String,
    ) -> Result<Vec<String>> {
        let Some(table) = table(kind) else {
            return Ok(Vec::new());
        };
        let library = library.to_owned();
        self.read(move |conn| {
            // `json_each` gives a list's values, or the one value of another field.
            let sql = format!(
                "SELECT id FROM {table} t WHERE library = ?1 AND EXISTS ( \
                 SELECT 1 FROM json_each(t.data, '$.{field}') v WHERE v.value = ?2 \
                 OR substr(v.value, 1, length(?2) + 1) = ?2 || '|')"
            );
            let mut statement = conn.prepare_cached(&sql)?;
            let rows = statement.query_map(params![library, value], |row| row.get(0))?;
            rows.collect()
        })
        .await
    }

    async fn items(
        &self,
        library: &str,
        kind: SyncKind,
        serie: Option<String>,
    ) -> Result<Vec<serde_json::Value>> {
        let Some(table) = table(kind) else {
            return Ok(Vec::new());
        };
        let library = library.to_owned();
        self.read(move |conn| {
            let mut sql = format!("SELECT data FROM {table} WHERE library = ?1");
            let mut values = vec![SqlValue::Text(library)];
            if kind == SyncKind::Episodes {
                if let Some(serie) = serie {
                    sql.push_str(" AND serie = ?2");
                    values.push(SqlValue::Text(serie));
                }
                sql.push_str(" ORDER BY serie, season, number");
            } else if kind == SyncKind::Medias {
                sql.push_str(" ORDER BY modified DESC, id DESC");
            } else {
                sql.push_str(" ORDER BY name COLLATE NOCASE, id");
            }
            let mut statement = conn.prepare_cached(&sql)?;
            let rows =
                statement.query_map(params_from_iter(values), |row| row.get::<_, String>(0))?;
            rows.map(|data| from_json(&data?)).collect()
        })
        .await
    }

    async fn count(&self, library: &str, kind: SyncKind) -> Result<u64> {
        let Some(table) = table(kind) else {
            return Ok(0);
        };
        let library = library.to_owned();
        self.read(move |conn| {
            let count: i64 = conn.query_row(
                &format!("SELECT COUNT(*) FROM {table} WHERE library = ?1"),
                [library],
                |row| row.get(0),
            )?;
            Ok(count.max(0) as u64)
        })
        .await
    }

    async fn file_links(&self, library: &str) -> Result<FileLinks> {
        /// The video medias of links `l`, as `catalog::is_video` reads a media.
        const VIDEO_JOIN: &str = "JOIN medias m ON m.library = l.library AND m.id = l.media              AND (m.type = 'video' OR json_extract(m.data, '$.mimetype') LIKE 'video/%')";
        let library = library.to_owned();
        self.read(move |conn| {
            let mut links = FileLinks::default();
            // Only the links its kind of library has: a movies library's movies, a shows
            // library's episodes, a books library's books; all three for another kind.
            let kind: Option<LibraryType> = (conn.query_row(
                "SELECT json_extract(data, '$.type') FROM libraries WHERE id = ?1",
                [&library],
                |row| row.get::<_, Option<String>>(0),
            ))
            .optional()?
            .flatten()
            .and_then(|kind| serde_json::from_value(serde_json::Value::String(kind)).ok());
            let (with_movies, with_episodes, with_books) = match kind {
                Some(LibraryType::Movies) => (true, false, false),
                Some(LibraryType::Shows) => (false, true, false),
                Some(LibraryType::Books) => (false, false, true),
                _ => (true, true, true),
            };
            if with_movies {
                // Only a video plays: a photo or a subtitle linked to a title is no file
                // of it.
                let mut movies = conn.prepare_cached(&format!(
                    "SELECT DISTINCT l.movie FROM media_movies l {VIDEO_JOIN} WHERE l.library = ?1",
                ))?;
                for movie in movies.query_map([&library], |row| row.get::<_, String>(0))? {
                    links.movies.insert(movie?);
                }
            }
            if with_episodes {
                // A media linked to a series without an episode is no episode's file.
                let mut episodes = conn.prepare_cached(&format!(
                    "SELECT l.serie, l.season, l.episode, l.episode_to FROM media_series l                  {VIDEO_JOIN} WHERE l.library = ?1 AND l.season IS NOT NULL                  AND l.episode IS NOT NULL",
                ))?;
                let rows = episodes.query_map([&library], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, Option<i64>>(3)?,
                    ))
                })?;
                for row in rows {
                    let (serie, season, first, last) = row?;
                    let number = |n: i64| u32::try_from(n).unwrap_or(0);
                    let first = number(first);
                    let span = EpisodeSpan {
                        season: number(season),
                        first,
                        last: last.map(number).unwrap_or(first).max(first),
                    };
                    links.episodes.entry(serie).or_default().push(span);
                }
            }
            if with_books {
                // Any media is a book's file: an EPUB, a PDF, an album of pages...
                let mut books = conn.prepare_cached(
                    "SELECT l.book, m.id, json_extract(m.data, '$.progress'),                  json_extract(m.data, '$.pages'), m.modified FROM media_books l                  JOIN medias m ON m.library = l.library AND m.id = l.media WHERE l.library = ?1",
                )?;
                let rows = books.query_map([&library], |row| {
                    // Counts read as numbers of any kind: a JSON number may be a float.
                    let count = |n: Option<f64>| n.filter(|n| *n > 0.).map(|n| n as u64);
                    Ok((
                        row.get::<_, String>(0)?,
                        BookFile {
                            media: row.get(1)?,
                            progress: count(row.get(2)?),
                            pages: count(row.get(3)?),
                            modified: row.get(4)?,
                        },
                    ))
                })?;
                for row in rows {
                    let (book, file) = row?;
                    links.books.entry(book).or_default().push(file);
                }
            }
            Ok(links)
        })
        .await
    }

    async fn actions(&self) -> Result<Vec<QueuedAction>> {
        self.read(|conn| {
            let mut statement = conn.prepare(
                "SELECT id, library, data, status, attempts, created, attempted, error, undo \
                 FROM actions ORDER BY id",
            )?;
            let rows = statement.query_map([], |row| {
                let data: String = row.get(2)?;
                let status: String = row.get(3)?;
                let undo: Option<String> = row.get(8)?;
                let Ok(action) = serde_json::from_str(&data) else {
                    return Ok(None);
                };
                Ok(Some(QueuedAction {
                    id: row.get(0)?,
                    library: row.get(1)?,
                    action,
                    status: if status == "failed" {
                        ActionStatus::Failed
                    } else {
                        ActionStatus::Pending
                    },
                    attempts: row.get(4)?,
                    created: row.get(5)?,
                    attempted: row.get(6)?,
                    error: row.get(7)?,
                    undo: undo.and_then(|undo| serde_json::from_str(&undo).ok()),
                }))
            })?;
            let mut actions = Vec::new();
            for row in rows {
                actions.extend(row?);
            }
            Ok(actions)
        })
        .await
    }

    async fn queue_actions(
        &self,
        library: &str,
        generation: i64,
        actions: Vec<QueuedAction>,
        replaced: Vec<i64>,
        changes: Changes,
    ) -> Result<(Vec<i64>, Written)> {
        let library = library.to_owned();
        let queued = self
            .write(move |tx| {
                if !library_stored(tx, &library)? {
                    return Ok(None);
                }
                for id in replaced {
                    tx.prepare_cached("DELETE FROM actions WHERE id = ?1")?
                        .execute([id])?;
                }
                let mut ids = Vec::with_capacity(actions.len());
                for action in &actions {
                    tx.prepare_cached(
                        "INSERT INTO actions (library, data, status, attempts, created, \
                         attempted, error, undo) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    )?
                    .execute(params![
                        library,
                        to_json(&action.action)?,
                        status_text(action.status),
                        action.attempts,
                        action.created,
                        action.attempted,
                        action.error,
                        action.undo.as_ref().map(to_json).transpose()?,
                    ])?;
                    ids.push(tx.last_insert_rowid());
                }
                let written = apply_changes(tx, &library, generation, changes)?;
                Ok(Some((ids, written)))
            })
            .await?;
        queued.ok_or_else(|| storage("the library is not in the local copy"))
    }

    async fn update_actions(&self, actions: Vec<QueuedAction>) -> Result<()> {
        self.write(move |tx| {
            for action in &actions {
                update_action(tx, action)?;
            }
            Ok(())
        })
        .await
    }

    async fn remove_actions(
        &self,
        library: &str,
        generation: i64,
        ids: Vec<i64>,
        changes: Changes,
    ) -> Result<Written> {
        let library = library.to_owned();
        self.write(move |tx| {
            for id in ids {
                tx.prepare_cached("DELETE FROM actions WHERE id = ?1")?
                    .execute([id])?;
            }
            if !library_stored(tx, &library)? {
                return Ok(Written::new());
            }
            apply_changes(tx, &library, generation, changes)
        })
        .await
    }

    async fn thumb(&self, library: &str, media: &str) -> Result<Option<ThumbRecord>> {
        let (library, media) = (library.to_owned(), media.to_owned());
        self.write(move |tx| {
            tx.prepare_cached("UPDATE thumbs SET accessed = ?1 WHERE library = ?2 AND media = ?3")?
                .execute(params![now_ms(), library, media])?;
            tx.prepare_cached(
                "SELECT library, media, size, version FROM thumbs WHERE library = ?1 AND media = ?2",
            )?
            .query_row(params![library, media], thumb_record)
            .optional()
        })
        .await
    }

    async fn thumbs(
        &self,
        library: &str,
        medias: Vec<String>,
        used: bool,
    ) -> Result<Vec<ThumbRecord>> {
        if medias.is_empty() {
            return Ok(Vec::new());
        }
        let library = library.to_owned();
        self.write(move |tx| {
            let mut records = Vec::with_capacity(medias.len());
            // Well under SQLite's limit on bound values.
            for chunk in medias.chunks(500) {
                let marks = vec!["?"; chunk.len()].join(",");
                let values = || std::iter::once(&library).chain(chunk);
                if used {
                    let sql = format!(
                        "UPDATE thumbs SET accessed = {} WHERE library = ? AND media IN ({marks})",
                        now_ms()
                    );
                    tx.prepare(&sql)?.execute(params_from_iter(values()))?;
                }
                let sql = format!(
                    "SELECT library, media, size, version FROM thumbs                      WHERE library = ? AND media IN ({marks})"
                );
                let mut statement = tx.prepare(&sql)?;
                let rows = statement.query_map(params_from_iter(values()), thumb_record)?;
                for record in rows {
                    records.push(record?);
                }
            }
            Ok(records)
        })
        .await
    }

    async fn put_thumb(&self, record: ThumbRecord) -> Result<()> {
        self.write(move |tx| {
            if !library_stored(tx, &record.library)? {
                return Ok(());
            }
            tx.prepare_cached(
                "INSERT INTO thumbs (library, media, size, version, accessed) VALUES (?1, ?2, ?3, ?4, ?5) \
                 ON CONFLICT(library, media) DO UPDATE SET size = excluded.size, \
                 version = excluded.version, accessed = excluded.accessed",
            )?
            .execute(params![
                record.library,
                record.media,
                i64::try_from(record.size).unwrap_or(i64::MAX),
                record.version,
                now_ms()
            ])?;
            Ok(())
        })
        .await
    }

    async fn remove_thumbs(&self, library: &str, medias: Vec<String>) -> Result<()> {
        let library = library.to_owned();
        self.write(move |tx| {
            for media in &medias {
                tx.prepare_cached("DELETE FROM thumbs WHERE library = ?1 AND media = ?2")?
                    .execute(params![library, media])?;
            }
            Ok(())
        })
        .await
    }

    async fn clear_thumbs(&self) -> Result<()> {
        self.write(|tx| tx.execute("DELETE FROM thumbs", []).map(|_| ()))
            .await
    }

    async fn clear_library_thumbs(&self, library: &str) -> Result<()> {
        let library = library.to_owned();
        self.write(move |tx| {
            tx.execute("DELETE FROM thumbs WHERE library = ?1", [library])
                .map(|_| ())
        })
        .await
    }

    async fn thumbs_size(&self) -> Result<u64> {
        self.read(|conn| {
            let size: i64 =
                conn.query_row("SELECT IFNULL(SUM(size), 0) FROM thumbs", [], |row| {
                    row.get(0)
                })?;
            Ok(size.max(0) as u64)
        })
        .await
    }

    async fn thumbs_over(&self, limit: u64) -> Result<Vec<ThumbRecord>> {
        self.read(move |conn| {
            let total: i64 =
                conn.query_row("SELECT IFNULL(SUM(size), 0) FROM thumbs", [], |row| {
                    row.get(0)
                })?;
            let mut excess = (total.max(0) as u64).saturating_sub(limit);
            let mut over = Vec::new();
            if excess == 0 {
                return Ok(over);
            }
            let mut statement = conn.prepare(
                "SELECT library, media, size, version FROM thumbs ORDER BY accessed ASC, rowid ASC",
            )?;
            let rows = statement.query_map([], thumb_record)?;
            for record in rows {
                let record = record?;
                // An empty entry (an item without an image, see `Mirror::item_image`)
                // frees nothing: kept, so the server is not asked again.
                if record.size == 0 {
                    continue;
                }
                excess = excess.saturating_sub(record.size);
                over.push(record);
                if excess == 0 {
                    break;
                }
            }
            Ok(over)
        })
        .await
    }

    async fn title_rows(
        &self,
        library: &str,
        query: TitleQuery,
    ) -> Result<Option<Ranked<TitleRow>>> {
        let library = library.to_owned();
        self.read(move |conn| titles::title_rows(conn, &library, &query).map(Some))
            .await
    }

    async fn title_keys(
        &self,
        library: &str,
        table: TitleTable,
        conditions: Vec<TitleCondition>,
    ) -> Result<Option<Vec<TitleKey>>> {
        let library = library.to_owned();
        self.read(move |conn| titles::title_keys(conn, &library, table, &conditions).map(Some))
            .await
    }

    async fn episode_rows(
        &self,
        library: &str,
        query: EpisodeQuery,
    ) -> Result<Option<Ranked<EpisodeRow>>> {
        let library = library.to_owned();
        self.read(move |conn| titles::episode_rows(conn, &library, &query).map(Some))
            .await
    }

    async fn next_up(
        &self,
        library: &str,
        now: i64,
        limit: usize,
    ) -> Result<Option<Ranked<NextUp>>> {
        let library = library.to_owned();
        self.read(move |conn| titles::next_up(conn, &library, now, limit).map(Some))
            .await
    }

    async fn tag_counts(&self, library: &str, table: TitleTable) -> Result<Option<Vec<TagCount>>> {
        let library = library.to_owned();
        self.read(move |conn| titles::tag_counts(conn, &library, table).map(Some))
            .await
    }

    async fn tagged_count(
        &self,
        library: &str,
        table: TitleTable,
        tags: Vec<String>,
    ) -> Result<Option<u64>> {
        let library = library.to_owned();
        self.read(move |conn| titles::tagged_count(conn, &library, table, &tags).map(Some))
            .await
    }

    async fn photo_backups(&self) -> Result<Vec<PhotoBackupLibrary>> {
        self.read(photos::libraries).await
    }

    async fn set_photo_backup(&self, library: &str, enabled: bool) -> Result<Vec<BackupPhoto>> {
        let library = library.to_owned();
        self.write(move |tx| photos::set_enabled(tx, &library, enabled))
            .await
    }

    async fn begin_photo_backup(&self, library: &str) -> Result<()> {
        let library = library.to_owned();
        self.write(move |tx| photos::begin(tx, &library)).await
    }

    async fn ask_photo_scan(&self) -> Result<()> {
        self.write(photos::ask_full_scan).await
    }

    async fn add_photos(
        &self,
        library: &str,
        photos: Vec<DevicePhoto>,
        scan: PhotoScan,
    ) -> Result<bool> {
        let library = library.to_owned();
        self.write(move |tx| photos::add(tx, &library, &photos, &scan))
            .await
    }

    async fn known_photos(&self, library: &str, photos: Vec<KnownPhoto>) -> Result<bool> {
        let library = library.to_owned();
        self.write(move |tx| photos::known(tx, &library, &photos))
            .await
    }

    async fn photos(&self, filter: PhotoFilter) -> Result<Vec<BackupPhoto>> {
        self.read(move |conn| photos::read(conn, &filter)).await
    }

    async fn update_photos(&self, photos: Vec<(BackupPhoto, BackupPhoto)>) -> Result<bool> {
        self.write(move |tx| photos::update(tx, &photos)).await
    }

    async fn retry_photos(&self, library: Option<String>, ids: Option<Vec<String>>) -> Result<()> {
        self.write(move |tx| photos::retry(tx, library.as_deref(), ids.as_deref()))
            .await
    }

    async fn forget_photos(&self, ids: Vec<String>) -> Result<()> {
        self.write(move |tx| photos::forget(tx, &ids)).await
    }

    async fn keep_photos(&self, ids: Vec<String>) -> Result<()> {
        self.write(move |tx| photos::keep(tx, &ids)).await
    }

    async fn photo_counts(&self, library: &str) -> Result<BackupCounts> {
        let library = library.to_owned();
        self.read(move |conn| photos::counts(conn, &library)).await
    }

    async fn photo_medias_deleted(&self, library: &str, medias: Vec<String>) -> Result<bool> {
        let library = library.to_owned();
        self.write(move |tx| photos::medias_deleted(tx, &library, &medias))
            .await
    }

    async fn known_keyring(&self, library: &str) -> Result<Option<KnownKeyring>> {
        let library = library.to_owned();
        let known = self
            .read(move |conn| {
                conn.query_row(
                    "SELECT key_id, revision, v1_dropped FROM known_keyrings WHERE library = ?1",
                    [&library],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?, row.get(2)?)),
                )
                .optional()
            })
            .await?;
        known
            .map(|(key_id, revision, v1_dropped)| {
                Ok(KnownKeyring {
                    key_id: key_id.parse()?,
                    revision: revision.max(0) as u64,
                    v1_dropped,
                })
            })
            .transpose()
    }

    async fn set_known_keyring(&self, library: &str, known: KnownKeyring) -> Result<()> {
        let library = library.to_owned();
        self.write(move |tx| {
            tx.execute(
                "INSERT INTO known_keyrings (library, key_id, revision, v1_dropped) \
                 VALUES (?1, ?2, ?3, ?4) ON CONFLICT(library) DO UPDATE SET \
                 key_id = excluded.key_id, revision = excluded.revision, \
                 v1_dropped = excluded.v1_dropped",
                params![
                    library,
                    known.key_id.to_string(),
                    i64::try_from(known.revision).unwrap_or(i64::MAX),
                    known.v1_dropped
                ],
            )?;
            Ok(())
        })
        .await
    }

    async fn media_records(&self, library: &str) -> Result<Vec<(String, String)>> {
        let library = library.to_owned();
        self.read(move |conn| {
            let mut statement = conn.prepare_cached(
                "SELECT id, json_extract(data, '$.record') FROM medias WHERE library = ?1 \
                 AND json_type(data, '$.record') = 'text'",
            )?;
            let rows = statement.query_map([&library], |row| Ok((row.get(0)?, row.get(1)?)))?;
            rows.collect()
        })
        .await
    }

    fn set_hidden_places(&self, library: &str, places: Vec<HiddenPlace>) {
        let mut held = self.places.lock().unwrap_or_else(PoisonError::into_inner);
        match places.is_empty() {
            true => held.remove(library),
            false => held.insert(library.to_owned(), Arc::new(places)),
        };
    }

    async fn medias_of_origin(&self, library: &str, id: &str) -> Result<Vec<MediaOrigin>> {
        let (library, id) = (library.to_owned(), id.to_owned());
        self.read(move |conn| photos::medias_of_origin(conn, &library, &id))
            .await
    }

    async fn close(&self) {
        self.close_connections().await;
    }
}

#[cfg(test)]
mod tests {
    use std::cmp::Ordering;
    use std::time::{Duration, Instant};

    use serde_json::json;

    use super::*;
    use crate::types::media::FileType;

    const LIB: &str = "f2b3c4d5-6e7f-4a8b-9c0d-1e2f3a4b5c6d";
    const SORTS: [RsSort; 7] = [
        RsSort::Modified,
        RsSort::Added,
        RsSort::Created,
        RsSort::Rating,
        RsSort::Name,
        RsSort::Size,
        RsSort::Duration,
    ];
    const ORDERS: [SqlOrder; 2] = [SqlOrder::ASC, SqlOrder::DESC];

    struct TestMedia {
        id: String,
        kind: &'static str,
        name: String,
        created: Option<i64>,
        added: Option<i64>,
        modified: i64,
        rating: Option<f32>,
        size: Option<i64>,
        duration: Option<i64>,
    }

    /// Small pseudo-random numbers (xorshift), the same on every run.
    struct Numbers(u64);

    impl Numbers {
        fn next(&mut self, below: u64) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0 % below
        }

        fn id(&mut self) -> String {
            format!("{:016x}{:016x}", self.next(u64::MAX), self.next(u64::MAX))
        }
    }

    /// Medias with few distinct values per sorted column, NULLs and names equal but for
    /// their case: many ties for the id to break.
    fn tied_medias(count: usize) -> Vec<TestMedia> {
        let mut numbers = Numbers(0x9e37_79b9_7f4a_7c15);
        let names = ["a.jpg", "A.jpg", "b.jpg", "B.JPG", "c.jpg"];
        (0..count)
            .map(|i| {
                let pick = |n: &mut Numbers, values: u64| n.next(values) as i64;
                TestMedia {
                    id: numbers.id(),
                    kind: if i % 3 == 0 { "video" } else { "photo" },
                    name: names[pick(&mut numbers, 5) as usize].to_owned(),
                    created: Some(pick(&mut numbers, 6)).filter(|v| *v > 0),
                    added: Some(pick(&mut numbers, 4)).filter(|v| *v > 0),
                    modified: pick(&mut numbers, 4),
                    rating: [None, Some(1.0), Some(2.5), Some(5.0)][pick(&mut numbers, 4) as usize],
                    size: Some(pick(&mut numbers, 3) * 10).filter(|v| *v > 0),
                    duration: Some(pick(&mut numbers, 4) - 1).filter(|v| *v >= 0),
                }
            })
            .collect()
    }

    fn insert(conn: &Connection, medias: &[TestMedia], description: usize) {
        let mut statement = conn
            .prepare(
                "INSERT INTO medias (library, id, type, name, created, added, modified, rating, \
                 size, gen, data) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 1, ?10)",
            )
            .unwrap();
        for m in medias {
            let data = json!({"id": m.id, "name": m.name, "type": m.kind,
                "mimetype": "image/jpeg", "created": m.created, "added": m.added,
                "modified": m.modified, "rating": m.rating, "size": m.size,
                "duration": m.duration, "width": 4032, "height": 3024, "thumbsize": 18000,
                "description": "x".repeat(description)});
            statement
                .execute(params![
                    LIB,
                    m.id,
                    m.kind,
                    m.name,
                    m.created,
                    m.added,
                    m.modified,
                    m.rating.map(f64::from),
                    m.size,
                    data.to_string()
                ])
                .unwrap();
        }
        // What `write_media` writes, from schema 9.
        if conn.prepare("SELECT duration FROM medias").is_ok() {
            conn.execute(
                "UPDATE medias SET duration = json_extract(data, '$.duration')",
                [],
            )
            .unwrap();
        }
    }

    /// A database at schema `version`.
    fn database(version: usize) -> Connection {
        let mut conn = Connection::open_in_memory().unwrap();
        schema(&mut conn, version);
        conn
    }

    fn schema(conn: &mut Connection, version: usize) {
        let tx = conn.transaction().unwrap();
        for sql in &MIGRATIONS[..version] {
            tx.execute_batch(sql).unwrap();
        }
        tx.pragma_update(None, "user_version", version as i64)
            .unwrap();
        tx.commit().unwrap();
    }

    fn query(sort: &RsSort, order: &SqlOrder, types: &[FileType]) -> MediaQuery {
        MediaQuery {
            sort: sort.clone(),
            order: order.clone(),
            types: types.to_vec(),
            ..Default::default()
        }
    }

    fn ids(medias: &[MediaItem]) -> Vec<String> {
        medias.iter().map(|m| m.item.id.clone()).collect()
    }

    /// NULL first, as SQLite.
    fn nulls_first<T: PartialOrd>(a: &Option<T>, b: &Option<T>) -> Ordering {
        match (a, b) {
            (Some(a), Some(b)) => a.partial_cmp(b).unwrap(),
            (a, b) => a.is_some().cmp(&b.is_some()),
        }
    }

    /// The ids in the order of `media_order`, written out.
    fn expected(medias: &[TestMedia], query: &MediaQuery) -> Vec<String> {
        let desc = query.order == SqlOrder::DESC;
        let directed = |o: Ordering| if desc { o.reverse() } else { o };
        let mut sorted: Vec<&TestMedia> = medias
            .iter()
            .filter(|m| {
                query.types.is_empty() || query.types.iter().any(|t| t.to_string() == m.kind)
            })
            .collect();
        sorted.sort_by(|a, b| {
            let value = match query.sort {
                RsSort::Modified => a.modified.cmp(&b.modified),
                RsSort::Added => nulls_first(&a.added, &b.added),
                RsSort::Created => nulls_first(&a.created, &b.created),
                RsSort::Size => nulls_first(&a.size, &b.size),
                RsSort::Duration => a.duration.unwrap_or(0).cmp(&b.duration.unwrap_or(0)),
                RsSort::Rating => nulls_first(&a.rating, &b.rating),
                RsSort::Name => a
                    .name
                    .to_ascii_lowercase()
                    .cmp(&b.name.to_ascii_lowercase()),
            };
            let mut ordering = directed(value);
            if query.sort == RsSort::Rating {
                // Newest added first, in both orders.
                ordering = ordering.then(nulls_first(&a.added, &b.added).reverse());
            }
            ordering.then(directed(a.id.cmp(&b.id)))
        });
        sorted.into_iter().map(|m| m.id.clone()).collect()
    }

    /// The plan of a page query, one line per step.
    fn plan(conn: &Connection, query: &MediaQuery, offset: usize) -> Vec<String> {
        let (sql, values) = medias_sql(LIB, query, &[], offset);
        let mut statement = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
        statement
            .query_map(params_from_iter(values), |row| row.get::<_, String>(3))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    fn all_queries() -> Vec<MediaQuery> {
        let mut queries = Vec::new();
        for sort in &SORTS {
            for order in &ORDERS {
                queries.push(query(sort, order, &[]));
                queries.push(query(sort, order, &[FileType::Video]));
                queries.push(query(sort, order, &[FileType::Photo, FileType::Video]));
            }
        }
        queries
    }

    /// Every query in full, then in pages of 7 by offset.
    fn read_all(conn: &Connection, query: &MediaQuery) -> (Vec<String>, Vec<String>) {
        let full = ids(&read_medias(conn, LIB, query, &[], 0).unwrap());
        let mut paged = Vec::new();
        let page = MediaQuery {
            limit: Some(7),
            ..query.clone()
        };
        loop {
            let medias = read_medias(conn, LIB, &page, &[], paged.len()).unwrap();
            if medias.is_empty() {
                break;
            }
            paged.extend(ids(&medias));
        }
        (full, paged)
    }

    /// The app's filters match their bounds in the copy, both ends included.
    #[cfg(feature = "app")]
    #[test]
    fn a_filters_bounds_match_both_ends() {
        use crate::app::filter::{Bounds, DayRange, MediaFilter, Sorting, utc_day_start};

        let conn = database(SCHEMA_VERSION);
        let insert = |id: &str, created: i64, size: i64, duration: i64, rating: f64| {
            let data = json!({"id": id, "name": id, "type": "video", "mimetype": "video/mp4",
                "created": created, "size": size, "duration": duration, "rating": rating});
            conn.execute(
                "INSERT INTO medias (library, id, type, name, created, added, modified, rating, \
                 size, duration, gen, data) VALUES (?1, ?2, 'video', ?2, ?3, 0, 0, ?4, ?5, ?6, 1, ?7)",
                params![LIB, id, created, rating, size, duration, data.to_string()],
            )
            .unwrap();
        };
        let day = |d| time::Date::from_calendar_date(2024, time::Month::March, d).unwrap();
        let (start, end) = (
            utc_day_start(day(12)).unwrap(),
            utc_day_start(day(15)).unwrap(),
        );
        const MB: i64 = 1024 * 1024;
        // Each media is just inside or just outside one bound.
        insert("taken-before", start - 1, MB, 60, 5.);
        insert("taken-first", start, MB, 60, 5.);
        insert("taken-last", end - 1, MB, 60, 5.);
        insert("taken-after", end, MB, 60, 5.);
        insert("size-under", start, MB - 1, 60, 5.);
        insert("size-over", start, 3 * MB, 60, 5.);
        insert("size-last", start, 3 * MB - 1, 60, 5.);
        insert("short", start, MB, 59, 5.);
        insert("long", start, MB, 121, 5.);
        insert("longest", start, MB, 120, 5.);
        insert("low", start, MB, 60, 3.9);
        insert("top", start, MB, 60, 10.);
        let filter = MediaFilter {
            taken: DayRange {
                from: Some(day(12)),
                to: Some(day(14)),
            },
            size_mb: Bounds {
                min: Some(1),
                max: Some(2),
            },
            duration_min: Bounds {
                min: Some(1),
                max: Some(2),
            },
            rating: Some((4, 10)),
            ..Default::default()
        };
        let query = filter.query(
            Sorting::by(crate::app::filter::SortKey::Name),
            utc_day_start,
        );
        let mut found = ids(&read_medias(&conn, LIB, &query, &[], 0).unwrap());
        found.sort();
        assert_eq!(
            found,
            ["longest", "size-last", "taken-first", "taken-last", "top"]
        );
    }

    /// Migration 9 copies the description and the duration of the medias an older copy
    /// holds out of their JSON, and the search and the duration filter read them there.
    #[test]
    fn the_search_and_the_duration_read_the_columns_migration_9_fills() {
        let mut conn = database(8);
        let medias = [
            ("a", "beach.jpg", json!("Sunny day"), json!(null)),
            ("b", "clip.mp4", json!(null), json!(90)),
            ("c", "talk.mp4", json!("At the Beach"), json!(30)),
            ("d", "odd.mp4", json!(7), json!("long")),
        ];
        for (id, name, description, duration) in medias {
            let data = json!({"id": id, "name": name, "type": "video", "mimetype": "video/mp4",
                "description": description, "duration": duration});
            conn.execute(
                "INSERT INTO medias (library, id, type, name, added, modified, gen, data) \
                 VALUES (?1, ?2, 'video', ?3, 0, 0, 1, ?4)",
                params![LIB, id, name, data.to_string()],
            )
            .unwrap();
        }
        migrate(&mut conn).unwrap();
        let columns: Vec<(String, Option<String>, Option<i64>)> = conn
            .prepare("SELECT id, description, duration FROM medias ORDER BY id")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(
            columns,
            [
                ("a".to_owned(), Some("Sunny day".to_owned()), None),
                ("b".to_owned(), None, Some(90)),
                ("c".to_owned(), Some("At the Beach".to_owned()), Some(30)),
                // Neither a text nor a number in the JSON: neither column.
                ("d".to_owned(), None, None),
            ]
        );
        let found = |text: Option<&str>, min_duration: Option<u64>| {
            let query = MediaQuery {
                text: text.map(str::to_owned),
                min_duration,
                ..Default::default()
            };
            let mut found = ids(&read_medias(&conn, LIB, &query, &[], 0).unwrap());
            found.sort();
            found
        };
        // The name or the description, whatever their case.
        assert_eq!(found(Some("beach"), None), ["a", "c"]);
        assert_eq!(found(None, Some(60)), ["b"]);
        assert_eq!(found(Some("beach"), Some(10)), ["c"]);
    }

    /// Migration 10: a tag filter finds the medias of the people who have the tag, or one
    /// under it, whatever writes or removes them, and every person is read again once.
    #[test]
    fn a_tag_finds_the_medias_of_its_people() {
        let mut conn = database(9);
        let state = json!({"generation": 1, "watermarks": {"people": 50, "medias": 60}});
        conn.execute(
            "INSERT INTO sync_state (library, state) VALUES (?1, ?2), ('odd', 'not json')",
            [LIB.to_owned(), state.to_string()],
        )
        .unwrap();
        // People copied before: one with tags already, others with none that read.
        for (id, data) in [
            ("tagged", r#"{"tags": ["old", 3, "old"]}"#),
            ("text", r#"{"tags": "old"}"#),
            ("without", "{}"),
            ("odd", "not json"),
        ] {
            conn.execute(
                "INSERT INTO people (library, id, modified, gen, data) VALUES ('before', ?1, 1, 1, ?2)",
                [id, data],
            )
            .unwrap();
        }
        migrate(&mut conn).unwrap();
        let tagged = |conn: &Connection| -> Vec<(String, String)> {
            let mut rows = conn
                .prepare("SELECT person, tag FROM people_tags WHERE library = 'before'")
                .unwrap();
            let rows = rows.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
            rows.map(Result::unwrap).collect()
        };
        assert_eq!(tagged(&conn), [("tagged".to_owned(), "old".to_owned())]);
        // Replaced, their tags are the new row's; tags that are no list are none.
        for (id, data) in [
            ("tagged", r#"{"tags": ["new"]}"#),
            ("text", r#"{"tags": {"a": "old"}}"#),
        ] {
            conn.execute(
                "INSERT OR REPLACE INTO people (library, id, modified, gen, data)
                    VALUES ('before', ?1, 2, 1, ?2)",
                [id, data],
            )
            .unwrap();
        }
        assert_eq!(tagged(&conn), [("tagged".to_owned(), "new".to_owned())]);
        conn.execute("DELETE FROM people WHERE library = 'before'", [])
            .unwrap();
        assert!(tagged(&conn).is_empty());
        let state: SyncState = conn
            .query_row(
                "SELECT state FROM sync_state WHERE library = ?1",
                [LIB],
                |r| Ok(from_json(&r.get::<_, String>(0)?).unwrap()),
            )
            .unwrap();
        assert_eq!(state.watermarks, [(SyncKind::Medias, 60)].into());

        let library = json!({"id": LIB, "name": "Photos", "type": "photos", "roles": ["admin"]});
        conn.execute(
            "INSERT OR REPLACE INTO libraries (id, position, data) VALUES (?1, 0, ?2)",
            [LIB.to_owned(), library.to_string()],
        )
        .unwrap();
        let tag = |id: &str, parent: Option<&str>| {
            serde_json::from_value(json!({"id": id, "name": id, "parent": parent, "alt": null,
                "modified": 1, "added": 1, "generated": false, "path": "/"}))
            .unwrap()
        };
        let person = |id: &str, tags: &[&str], modified: u64| crate::types::person::Person {
            id: id.into(),
            name: id.into(),
            tags: Some(tags.iter().map(|t| (*t).to_owned()).collect()),
            modified,
            ..Default::default()
        };
        let media = |id: &str, relations: serde_json::Value| {
            serde_json::from_value(json!({"id": id, "name": id, "type": "photo",
                "mimetype": "image/jpeg", "added": 1, "modified": 1, "relations": relations}))
            .unwrap()
        };
        let write = |conn: &mut Connection, changes: Changes| {
            let tx = conn.transaction().unwrap();
            apply_changes(&tx, LIB, 1, changes).unwrap();
            tx.commit().unwrap();
        };
        let found = |conn: &Connection, tags: &[&str], conf: Option<u16>| {
            let query = MediaQuery {
                tags: tags.iter().map(|t| (*t).to_owned()).collect(),
                tags_confidence: conf,
                sort: RsSort::Name,
                order: SqlOrder::ASC,
                ..Default::default()
            };
            ids(&read_medias(conn, LIB, &query, &[], 0).unwrap())
        };
        let changes = Changes {
            tags: vec![
                tag("people", None),
                tag("family", Some("people")),
                tag("beach", None),
            ],
            people: vec![
                // Listed twice: kept once.
                person("alice", &["family", "family"], 1),
                person("bob", &["family"], 1),
            ],
            medias: vec![
                media(
                    "both",
                    json!({"people": [{"id": "alice"}, {"id": "bob"}],
                    "tags": [{"id": "family"}]}),
                ),
                media(
                    "by-alice",
                    json!({"people": [{"id": "alice", "conf": 10}],
                    "tags": [{"id": "beach", "conf": 40}]}),
                ),
                media("neither", json!({"people": [{"id": "carol"}]})),
            ],
            ..Default::default()
        };
        write(&mut conn, changes);
        // Once each, by the tag or the one above it; the confidence is for the medias' own.
        assert_eq!(found(&conn, &["family"], None), ["both", "by-alice"]);
        assert_eq!(found(&conn, &["people"], Some(90)), ["both", "by-alice"]);
        assert!(found(&conn, &["beach"], Some(90)).is_empty());
        // Several tags: each on the media or on any of its people.
        assert_eq!(found(&conn, &["people", "beach"], None), ["by-alice"]);
        let query = MediaQuery {
            tags: vec!["people".into()],
            ..query(&RsSort::Created, &SqlOrder::DESC, &[])
        };
        let plan = plan(&conn, &query, 0);
        for index in ["media_people_person", "media_tags_tag"] {
            let covering = format!("USING COVERING INDEX {index}");
            assert!(plan.iter().any(|s| s.contains(&covering)), "{plan:#?}");
        }
        let tags_read = "people_tags USING PRIMARY KEY (library=? AND tag=?)";
        assert!(plan.iter().any(|s| s.contains(tags_read)), "{plan:#?}");

        // Taken off, then the person removed: the medias' own tags stay.
        let untagged = Changes {
            people: vec![person("alice", &[], 2)],
            ..Default::default()
        };
        write(&mut conn, untagged);
        assert_eq!(found(&conn, &["family"], None), ["both"]);
        let tagged = Changes {
            people: vec![person("alice", &["family"], 3)],
            ..Default::default()
        };
        write(&mut conn, tagged);
        assert_eq!(found(&conn, &["family"], None), ["both", "by-alice"]);
        let removed = Changes {
            removed: ["alice", "bob"]
                .map(|id| super::super::store::Removal {
                    kind: SyncKind::People,
                    id: id.into(),
                    date: None,
                })
                .into(),
            ..Default::default()
        };
        write(&mut conn, removed);
        assert_eq!(found(&conn, &["family"], None), ["both"]);
        let left: i64 = (conn)
            .query_row("SELECT COUNT(*) FROM people_tags", [], |r| r.get(0))
            .unwrap();
        assert_eq!(left, 0);
    }

    #[test]
    fn the_medias_of_each_person_are_counted_from_the_index() {
        let conn = database(SCHEMA_VERSION);
        for (library, media, person) in [
            (LIB, "m1", "alice"),
            (LIB, "m1", "alice"),
            (LIB, "m1", "bob"),
            (LIB, "m2", "alice"),
            ("other", "m3", "alice"),
        ] {
            conn.execute(
                "INSERT INTO media_people (library, media, person) VALUES (?1, ?2, ?3)",
                [library, media, person],
            )
            .unwrap();
        }
        let counts = people_media_counts(&conn, LIB).unwrap();
        assert_eq!(counts, [("alice".into(), 2), ("bob".into(), 1)].into());
        assert!(people_media_counts(&conn, "none").unwrap().is_empty());
        let plan: Vec<String> = conn
            .prepare(&format!("EXPLAIN QUERY PLAN {PEOPLE_MEDIA_COUNTS}"))
            .unwrap()
            .query_map([LIB], |row| row.get(3))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        let index = "COVERING INDEX media_people_person";
        assert!(plan.iter().any(|s| s.contains(index)), "{plan:?}");
        assert!(!plan.iter().any(|s| s.contains("FOR GROUP BY")), "{plan:?}");
    }

    /// The ids matching a query among some: those a filter keeps, none without ids.
    #[test]
    fn the_medias_matching_a_query_among_some() {
        let store = SqliteStore::open_in_memory().unwrap();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            store
                .run(&store.writer, |conn| {
                    for (id, name, duration) in [
                        ("a", "beach.jpg", 10),
                        ("b", "Beach day.mp4", 90),
                        ("c", "city.mp4", 90),
                    ] {
                        let data = json!({"id": id, "name": name, "type": "video",
                            "mimetype": "video/mp4", "duration": duration});
                        conn.execute(
                            "INSERT INTO medias (library, id, type, name, added, modified, \
                             duration, gen, data) VALUES (?1, ?2, 'video', ?3, 0, 0, ?4, 1, ?5)",
                            params![LIB, id, name, duration, data.to_string()],
                        )?;
                    }
                    Ok(())
                })
                .await
                .unwrap();
            let matching = |text: Option<&str>, min_duration: Option<u64>, ids: &[&str]| {
                let query = MediaQuery {
                    text: text.map(str::to_owned),
                    min_duration,
                    ..Default::default()
                };
                let ids = ids.iter().map(|id| id.to_string()).collect();
                let store = store.clone();
                async move {
                    let mut found = store.medias_matching(LIB, query, ids).await.unwrap();
                    found.sort();
                    found
                }
            };
            assert_eq!(
                matching(Some("beach"), None, &["a", "b", "c"]).await,
                ["a", "b"]
            );
            assert_eq!(
                matching(Some("beach"), Some(60), &["a", "b", "c"]).await,
                ["b"]
            );
            assert_eq!(matching(None, None, &["c", "gone"]).await, ["c"]);
            assert!(matching(Some("beach"), None, &[]).await.is_empty());
            // More ids than one statement takes: read by chunks.
            let gone: Vec<String> = (0..600).map(|n| format!("gone-{n}")).collect();
            let mut many: Vec<&str> = vec!["a"];
            many.extend(gone.iter().map(String::as_str));
            many.push("b");
            assert_eq!(matching(Some("beach"), None, &many).await, ["a", "b"]);
        });
    }

    /// The search and the duration filter read the ids from their own index, never the
    /// rows of the library (their JSON is on the way to the columns).
    #[test]
    fn the_search_and_the_duration_read_their_index() {
        let conn = database(SCHEMA_VERSION);
        let search = MediaQuery {
            text: Some("beach".to_owned()),
            ..query(&RsSort::Added, &SqlOrder::DESC, &[])
        };
        let plan_text = plan(&conn, &search, 0);
        assert!(
            plan_text
                .iter()
                .any(|step| step.contains("COVERING INDEX medias_text")),
            "{plan_text:?}"
        );
        let long = MediaQuery {
            min_duration: Some(60),
            ..query(&RsSort::Added, &SqlOrder::DESC, &[])
        };
        let short = MediaQuery {
            max_duration: Some(60),
            ..query(&RsSort::Added, &SqlOrder::DESC, &[])
        };
        for duration in [long, short] {
            let plan_duration = plan(&conn, &duration, 0);
            assert!(
                plan_duration
                    .iter()
                    .any(|step| step.contains("COVERING INDEX medias_duration")),
                "{plan_duration:?}"
            );
        }
    }

    /// What a sync writes fills the description and the duration, and a newer version
    /// replaces or clears them: the search and the duration filter follow.
    #[test]
    fn the_search_and_the_duration_follow_what_is_written() {
        let mut conn = database(SCHEMA_VERSION);
        let write = |conn: &mut Connection, generation: i64, medias: Vec<serde_json::Value>| {
            let changes = Changes {
                medias: (medias.into_iter())
                    .map(|media| serde_json::from_value(media).unwrap())
                    .collect(),
                ..Default::default()
            };
            let tx = conn.transaction().unwrap();
            apply_changes(&tx, LIB, generation, changes).unwrap();
            tx.commit().unwrap();
        };
        let media = |id: &str, modified: i64, description: serde_json::Value, duration| {
            json!({"id": id, "name": format!("{id}.mp4"), "type": "video",
                "mimetype": "video/mp4", "added": 0, "modified": modified,
                "description": description, "duration": duration})
        };
        let found = |conn: &Connection,
                     text: Option<&str>,
                     min_duration: Option<u64>,
                     max_duration: Option<u64>| {
            let query = MediaQuery {
                text: text.map(str::to_owned),
                min_duration,
                max_duration,
                ..Default::default()
            };
            let mut found = ids(&read_medias(conn, LIB, &query, &[], 0).unwrap());
            found.sort();
            found
        };
        write(
            &mut conn,
            1,
            vec![
                media("a", 1, json!("Sunny beach"), json!(90)),
                media("b", 1, json!(null), json!(30)),
            ],
        );
        assert_eq!(found(&conn, Some("BEACH"), None, None), ["a"]);
        assert_eq!(found(&conn, None, Some(60), None), ["a"]);
        assert_eq!(found(&conn, None, None, Some(60)), ["b"]);

        // The description moves to the other one; the first loses its duration, and a
        // media without one is under no bound.
        write(
            &mut conn,
            2,
            vec![
                media("a", 2, json!(null), json!(null)),
                media("b", 2, json!("Beach walk"), json!(30)),
            ],
        );
        assert_eq!(found(&conn, Some("beach"), None, None), ["b"]);
        assert_eq!(found(&conn, None, None, Some(60)), ["b"]);
        assert!(found(&conn, None, Some(60), None).is_empty());
    }

    /// Migration 12: the codecs of the medias there, then of those written, and the
    /// duration as a sort.
    #[test]
    fn a_copy_of_the_previous_version_gets_its_codecs_and_its_duration_sort() {
        let mut conn = database(11);
        for (id, codecs, duration) in [
            ("two", json!(["h264", "MJPEG"]), Some(30)),
            ("one", json!(["hevc"]), Some(90)),
            ("none", json!([]), None),
            ("photo", json!(null), None),
            ("odd", json!("h264"), Some(0)),
        ] {
            let data = json!({"id": id, "name": id, "type": "video", "mimetype": "video/mp4",
                "vcodecs": codecs, "duration": duration});
            conn.execute(
                "INSERT INTO medias (library, id, type, name, added, modified, duration, gen, data) \
                 VALUES (?1, ?2, 'video', ?2, 0, 0, ?3, 1, ?4)",
                params![LIB, id, duration, data.to_string()],
            )
            .unwrap();
        }
        migrate(&mut conn).unwrap();
        // The odd one's JSON is no media: only its columns are read here.
        let found = |conn: &Connection, codec: &str| -> Vec<String> {
            let query = MediaQuery {
                vcodec: Some(codec.to_owned()),
                sort: RsSort::Duration,
                ..Default::default()
            };
            ids(&read_medias(conn, LIB, &query, &[], 0).unwrap())
        };
        assert_eq!(found(&conn, "h264"), ["two"]);
        assert_eq!(found(&conn, "mjpeg"), ["two"]);
        assert_eq!(found(&conn, "HEVC"), ["one"]);
        // The whole codec, as on the server: not a part of one.
        assert!(found(&conn, "264").is_empty() && found(&conn, "h264,mjpeg").len() == 1);
        // A codec is a word, never a pattern.
        assert!(found(&conn, "h26_").is_empty() && found(&conn, "%").is_empty());
        // Any spelling of a codec finds the medias of the others.
        assert_eq!(
            (found(&conn, "AVC1"), found(&conn, "h265")),
            (vec!["two".to_owned()], vec!["one".to_owned()])
        );
        let codecs = |conn: &Connection| -> Vec<String> {
            read_video_codecs(conn, LIB).unwrap().into_iter().collect()
        };
        assert_eq!(codecs(&conn), ["h264", "hevc", "mjpeg"]);

        let write = |conn: &mut Connection, id: &str, codecs: serde_json::Value| {
            let media = json!({"id": id, "name": id, "type": "video", "mimetype": "video/mp4",
                "modified": 9, "vcodecs": codecs, "duration": 10});
            let changes = Changes {
                medias: vec![serde_json::from_value(media).unwrap()],
                ..Default::default()
            };
            let tx = conn.transaction().unwrap();
            apply_changes(&tx, LIB, 2, changes).unwrap();
            tx.commit().unwrap();
        };
        write(&mut conn, "photo", json!(["av1", "h264"]));
        write(&mut conn, "one", json!(null));
        assert_eq!(found(&conn, "h264"), ["two", "photo"]);
        assert!(found(&conn, "hevc").is_empty());
        assert_eq!(codecs(&conn), ["av1", "h264", "mjpeg"]);

        let steps = |sql: &str, values: Vec<SqlValue>| -> Vec<String> {
            let mut statement = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
            let rows = statement.query_map(params_from_iter(values), |row| row.get(3));
            rows.unwrap().map(Result::unwrap).collect()
        };
        let plan = steps(VIDEO_CODECS, vec![SqlValue::Text(LIB.to_owned())]);
        let index = "COVERING INDEX medias_vcodecs";
        assert!(plan.iter().any(|s| s.contains(index)), "{plan:?}");
        assert!(!plan.iter().any(|s| s.contains("TEMP")), "{plan:?}");
        let query = MediaQuery {
            vcodec: Some("h264".to_owned()),
            ..Default::default()
        };
        let (sql, values) = medias_sql(LIB, &query, &[], 0);
        let plan = steps(&sql, values);
        assert!(plan.iter().any(|s| s.contains(index)), "{plan:?}");
    }

    /// Page after page with the server's keys, each media once: also those without a
    /// duration and those of 0, the shortest, mixed by their ids.
    #[test]
    fn the_servers_keys_page_by_duration() {
        let mut conn = database(MIGRATIONS.len());
        let durations = [
            ("a", None),
            ("b", Some(90)),
            ("c", Some(5)),
            ("d", None),
            ("e", Some(0)),
            ("f", None),
        ];
        let medias = durations.iter().map(|(id, duration)| {
            let media = json!({"id": id, "name": id, "type": "video", "mimetype": "video/mp4",
                "modified": 1, "duration": duration});
            serde_json::from_value(media).unwrap()
        });
        let changes = Changes {
            medias: medias.collect(),
            ..Default::default()
        };
        let tx = conn.transaction().unwrap();
        apply_changes(&tx, LIB, 1, changes).unwrap();
        tx.commit().unwrap();
        for (order, expected) in [
            (SqlOrder::DESC, ["b", "c", "f", "e", "d", "a"]),
            (SqlOrder::ASC, ["a", "d", "e", "f", "c", "b"]),
        ] {
            let mut query = MediaQuery {
                sort: RsSort::Duration,
                order,
                limit: Some(1),
                ..Default::default()
            };
            let mut found = Vec::new();
            while let Some(media) = read_medias(&conn, LIB, &query, &[], 0).unwrap().pop() {
                query.page_key = crate::library::next_page_key(&query.sort, &media.item);
                found.push(media.item.id);
                assert!(found.len() <= expected.len(), "{found:?}");
            }
            assert_eq!(found, expected);
        }
    }

    /// The filters of the grid, alone and together, against the same rules written out:
    /// the medias and their order, their number, those matching, and their dates.
    #[test]
    fn the_filters_match_a_plain_reading_of_their_rules() {
        // A tag under another, itself under a third; one of a person; one alone.
        const TAGS: [(&str, Option<&str>); 5] = [
            ("top", None),
            ("middle", Some("top")),
            ("low", Some("middle")),
            ("alone", None),
            ("unused", None),
        ];
        const CODECS: [&str; 4] = ["h264", "HEVC", "h26", "hvc1"];
        const PEOPLE: [(&str, &[&str]); 3] =
            [("alice", &["low"]), ("bob", &["alone"]), ("carol", &[])];
        struct Plain {
            id: String,
            created: Option<i64>,
            duration: Option<i64>,
            tags: Vec<(&'static str, Option<u16>)>,
            people: Vec<usize>,
            codecs: Vec<&'static str>,
            /// 0 for one without a size.
            width: i64,
        }
        impl Plain {
            fn shape(&self) -> f32 {
                match self.width {
                    0 => 16. / 9.,
                    width => width as f32 / 1000.,
                }
            }
        }
        let mut numbers = Numbers(0x51_7c_c1_b7_27_22_0a_95);
        let medias: Vec<Plain> = (0..400)
            .map(|_| {
                let mut some = |count: usize, one_in: u64| -> Vec<usize> {
                    (0..count).filter(|_| numbers.next(one_in) == 0).collect()
                };
                let (tags, people, codecs) = (some(4, 5), some(3, 5), some(4, 3));
                let mut value = |below: u64| Some(numbers.next(below) as i64).filter(|v| *v > 0);
                Plain {
                    created: value(20),
                    duration: value(6).map(|v| v - 1),
                    tags: (tags.into_iter())
                        .map(|t| (TAGS[t].0, value(4).map(|v| v as u16 * 30)))
                        .collect(),
                    people,
                    codecs: codecs.into_iter().map(|c| CODECS[c]).collect(),
                    width: value(3000).unwrap_or(0),
                    id: numbers.id(),
                }
            })
            .collect();

        let mut conn = database(SCHEMA_VERSION);
        let library = json!({"id": LIB, "name": "Photos", "type": "photos", "roles": ["admin"]});
        conn.execute(
            "INSERT INTO libraries (id, position, data) VALUES (?1, 0, ?2)",
            [LIB.to_owned(), library.to_string()],
        )
        .unwrap();
        let changes = Changes {
            tags: (TAGS.iter())
                .map(|(id, parent)| {
                    serde_json::from_value(json!({"id": id, "name": id, "parent": parent,
                        "alt": null, "modified": 1, "added": 1, "generated": false, "path": "/"}))
                    .unwrap()
                })
                .collect(),
            people: (PEOPLE.iter())
                .map(|(id, tags)| crate::types::person::Person {
                    id: (*id).into(),
                    name: (*id).into(),
                    tags: Some(tags.iter().map(|t| (*t).to_owned()).collect()),
                    ..Default::default()
                })
                .collect(),
            medias: (medias.iter())
                .map(|m| {
                    let tags = m
                        .tags
                        .iter()
                        .map(|(id, conf)| json!({"id": id, "conf": conf}));
                    let people = m.people.iter().map(|p| json!({"id": PEOPLE[*p].0}));
                    serde_json::from_value(json!({"id": m.id, "name": m.id, "type": "video",
                        "mimetype": "video/mp4", "created": m.created, "modified": 1,
                        "duration": m.duration, "vcodecs": m.codecs, "width": m.width,
                        "height": 1000, "relations":
                        {"tags": tags.collect::<Vec<_>>(), "people": people.collect::<Vec<_>>()}}))
                    .unwrap()
                })
                .collect(),
            ..Default::default()
        };
        let tx = conn.transaction().unwrap();
        apply_changes(&tx, LIB, 1, changes).unwrap();
        tx.commit().unwrap();

        // Whether `tag` is `wanted` or under it.
        fn under(tag: &str, wanted: &str) -> bool {
            tag == wanted
                || (TAGS.iter().find(|(id, _)| *id == tag))
                    .and_then(|(_, parent)| *parent)
                    .is_some_and(|parent| under(parent, wanted))
        }
        let has = |media: &Plain, wanted: &str, conf: Option<u16>| {
            let on_it = (media.tags.iter()).any(|(tag, tag_conf)| {
                under(tag, wanted) && conf.is_none_or(|conf| tag_conf.unwrap_or(100) >= conf)
            });
            let on_people = (media.people.iter())
                .any(|person| PEOPLE[*person].1.iter().any(|tag| under(tag, wanted)));
            on_it || on_people
        };
        let lists: [&[&str]; 5] = [&[], &["top"], &["low"], &["alone", "middle"], &["unused"]];
        let mut checked = 0;
        for asked in lists {
            for left_out in lists {
                for conf in [None, Some(50), Some(90)] {
                    for codec in [None, Some("hevc"), Some("h26"), Some("none")] {
                        for sort in [RsSort::Duration, RsSort::Created] {
                            for order in &ORDERS {
                                let owned = |list: &[&str]| -> Vec<String> {
                                    list.iter().map(|t| (*t).to_owned()).collect()
                                };
                                let query = MediaQuery {
                                    tags: owned(asked),
                                    excluded_tags: owned(left_out),
                                    tags_confidence: conf,
                                    vcodec: codec.map(str::to_owned),
                                    ..self::query(&sort, order, &[])
                                };
                                let value = |m: &Plain| match sort {
                                    RsSort::Duration => Some(m.duration.unwrap_or(0)),
                                    _ => m.created,
                                };
                                let mut expected: Vec<&Plain> = (medias.iter())
                                    .filter(|m| asked.iter().all(|t| has(m, t, conf)))
                                    .filter(|m| !left_out.iter().any(|t| has(m, t, conf)))
                                    .filter(|m| {
                                        codec.is_none_or(|codec| {
                                            m.codecs.iter().any(|c| {
                                                c.eq_ignore_ascii_case(codec)
                                                    || codec == "hevc" && *c == "hvc1"
                                            })
                                        })
                                    })
                                    .collect();
                                expected.sort_by(|a, b| {
                                    nulls_first(&value(a), &value(b)).then(a.id.cmp(&b.id))
                                });
                                if *order == SqlOrder::DESC {
                                    expected.reverse();
                                }
                                let wanted: Vec<&str> =
                                    expected.iter().map(|m| m.id.as_str()).collect();
                                let found = ids(&read_medias(&conn, LIB, &query, &[], 0).unwrap());
                                assert_eq!(found, wanted, "{query:?}");
                                if sort == RsSort::Created {
                                    let dates = read_media_dates(&conn, LIB, &query, &[]).unwrap();
                                    let wanted: Vec<_> =
                                        expected.iter().map(|m| m.created).collect();
                                    assert_eq!(dates, wanted, "{query:?}");
                                }
                                let shapes = read_media_shapes(&conn, LIB, &query, &[]).unwrap();
                                let wanted: Vec<_> = expected.iter().map(|m| m.shape()).collect();
                                assert_eq!(shapes, wanted, "{query:?}");
                                checked += found.len();
                            }
                        }
                    }
                }
            }
        }
        assert!(checked > 10_000, "the filters keep medias: {checked}");
    }

    /// The dates of the grid come from an index alone.
    #[test]
    fn dates_read_their_index_alone() {
        let conn = database(SCHEMA_VERSION);
        insert_positions(&conn);
        let steps = |(sql, values): (String, Vec<SqlValue>)| -> Vec<String> {
            let mut statement = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
            let rows = statement.query_map(params_from_iter(values), |row| row.get(3));
            rows.unwrap().map(Result::unwrap).collect()
        };
        for (sort, index) in [
            (RsSort::Created, "medias_created"),
            (RsSort::Added, "medias_added"),
        ] {
            for order in &ORDERS {
                let query = query(&sort, order, &[FileType::Photo]);
                let plan = steps(media_dates_sql(LIB, &query, &[]));
                let index = format!("SEARCH m USING COVERING INDEX {index} (library=?)");
                assert_eq!(plan, [index]);
            }
        }
    }

    /// The shapes of a grid come from its sort's index alone, whatever the filters: read
    /// from the medias, they are past their JSON (seconds on a large library).
    #[test]
    fn shapes_read_their_index_alone() {
        let conn = database(SCHEMA_VERSION);
        insert_positions(&conn);
        let steps = |query: &MediaQuery| -> Vec<String> {
            let (sql, values) = media_shapes_sql(LIB, query, &[]);
            let mut statement = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
            let rows = statement.query_map(params_from_iter(values), |row| row.get(3));
            rows.unwrap().map(Result::unwrap).collect()
        };
        for query in all_queries() {
            let plan = steps(&query);
            let what = format!("{:?} {:?} {plan:?}", query.sort, query.order);
            assert_eq!(plan.len(), 1, "{what}");
            assert!(
                plan[0].starts_with("SEARCH m USING COVERING INDEX medias_"),
                "{what}"
            );
            let filtered = MediaQuery {
                tags: vec!["t".into()],
                people: vec!["p".into()],
                ..query
            };
            let plan = steps(&filtered);
            let medias: Vec<_> = plan.iter().filter(|s| s.contains(" m ")).collect();
            assert_eq!(medias.len(), 1, "{plan:?}");
            assert!(medias[0].contains("COVERING INDEX medias_"), "{plan:?}");
        }
    }

    /// The migration gives a media the very shape a sync writes.
    #[test]
    fn the_migration_writes_the_shapes_a_sync_does() {
        let mut medias = Vec::new();
        let sizes = [None, Some(0), Some(1), Some(333), Some(3024), Some(4032)];
        for mimetype in ["image/jpeg", "image/avif", "video/mp4"] {
            for orientation in [None, Some(1), Some(3), Some(5), Some(6), Some(8), Some(9)] {
                for width in sizes {
                    for height in sizes {
                        let id = medias.len().to_string();
                        medias.push(json!({"id": id, "name": id, "type": "photo", "modified": 1,
                            "mimetype": mimetype, "width": width, "height": height,
                            "orientation": orientation}));
                    }
                }
            }
        }
        let library = json!({"id": LIB, "name": "Photos", "type": "photos", "roles": ["admin"]});
        let mut old = database(12);
        for media in &medias {
            old.execute(
                "INSERT INTO medias (library, id, type, name, modified, gen, data) \
                 VALUES (?1, ?2, 'photo', ?2, 1, 1, ?3)",
                [LIB, media["id"].as_str().unwrap(), &media.to_string()],
            )
            .unwrap();
        }
        // One that does not read has no shape, and does not keep the copy from opening.
        old.execute(
            "INSERT INTO medias (library, id, type, name, modified, gen, data) \
             VALUES ('other', 'broken', 'photo', 'broken', 1, 1, '{bad')",
            [],
        )
        .unwrap();
        migrate(&mut old).unwrap();
        let mut new = database(SCHEMA_VERSION);
        new.execute(
            "INSERT INTO libraries (id, position, data) VALUES (?1, 0, ?2)",
            [LIB.to_owned(), library.to_string()],
        )
        .unwrap();
        let changes = Changes {
            medias: (medias.iter())
                .map(|media| serde_json::from_value(media.clone()).unwrap())
                .collect(),
            ..Default::default()
        };
        let tx = new.transaction().unwrap();
        apply_changes(&tx, LIB, 1, changes).unwrap();
        tx.commit().unwrap();
        let shapes = |conn: &Connection| -> Vec<(String, Option<i64>)> {
            let mut statement = conn
                .prepare("SELECT id, shape FROM medias WHERE library = ?1 ORDER BY id")
                .unwrap();
            let rows = statement.query_map([LIB], |row| Ok((row.get(0)?, row.get(1)?)));
            rows.unwrap().map(Result::unwrap).collect()
        };
        let (old, new) = (shapes(&old), shapes(&new));
        assert_eq!(old, new);
        assert_eq!(
            new.iter().filter(|(_, shape)| shape.is_some()).count(),
            3 * 7 * 16
        );
    }

    /// A read takes a free connection: it never waits behind a slow read while another
    /// connection is free.
    #[test]
    fn a_read_takes_a_free_connection() {
        let conns: Vec<Conn> = (0..READERS)
            .map(|_| Mutex::new(Some(Connection::open_in_memory().unwrap())))
            .collect();
        let next = AtomicUsize::new(0);
        let held: Vec<_> = (0..READERS).map(|_| lock_any(&conns, &next)).collect();
        // Each its own connection.
        for (index, guard) in held.iter().enumerate() {
            let connection = guard.as_ref().unwrap();
            for other in &held[index + 1..] {
                assert!(!std::ptr::eq(connection, other.as_ref().unwrap()));
            }
        }
        drop(held);
        // One busy: the next read takes another.
        let busy = conns[0].lock().unwrap();
        let free = lock_any(&conns, &next);
        assert!(!std::ptr::eq(
            busy.as_ref().unwrap(),
            free.as_ref().unwrap()
        ));
    }

    #[test]
    fn pages_keep_their_order_and_break_ties_by_id() {
        let conn = database(SCHEMA_VERSION);
        let medias = tied_medias(300);
        insert(&conn, &medias, 10);
        for query in all_queries() {
            let expected = expected(&medias, &query);
            let (full, paged) = read_all(&conn, &query);
            let what = format!("{:?} {:?} {:?}", query.sort, query.order, query.types);
            assert_eq!(full, expected, "{what}");
            assert_eq!(paged, expected, "{what} by pages");
        }
    }

    #[test]
    fn every_sort_reads_its_index_without_sorting() {
        let conn = database(SCHEMA_VERSION);
        insert(&conn, &tied_medias(50), 10);
        for query in all_queries() {
            let plan = plan(&conn, &query, 12_000);
            let what = format!(
                "{:?} {:?} {:?}: {plan:?}",
                query.sort, query.order, query.types
            );
            assert!(
                plan.iter().all(|step| !step.contains("TEMP B-TREE")),
                "{what}"
            );
            assert!(
                plan.iter().any(|step| step.contains("USING INDEX medias_")),
                "{what}"
            );
        }
        // The grid's query: newest created first, by offset.
        let default = query(&RsSort::Created, &SqlOrder::DESC, &[]);
        assert_eq!(
            plan(&conn, &default, 24_000),
            ["SEARCH m USING INDEX medias_created (library=?)"]
        );
    }

    #[test]
    fn migrates_a_database_of_the_previous_version() {
        let mut conn = database(1);
        let medias = tied_medias(200);
        insert(&conn, &medias, 10);
        let queries = all_queries();
        // The duration is no column yet.
        let read = |conn: &Connection, query: &MediaQuery| {
            (query.sort != RsSort::Duration).then(|| read_all(conn, query))
        };
        let before: Vec<_> = queries.iter().map(|q| read(&conn, q)).collect();
        // The old indexes miss the tie-break: SQLite sorts.
        let default = query(&RsSort::Created, &SqlOrder::DESC, &[]);
        assert!(
            plan(&conn, &default, 0)
                .iter()
                .any(|s| s.contains("TEMP B-TREE"))
        );

        migrate(&mut conn).unwrap();

        let version: i64 = conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(version as usize, SCHEMA_VERSION);
        for (query, before) in queries.iter().zip(before) {
            let after = read_all(&conn, query);
            if let Some(before) = before {
                assert_eq!(after, before, "{:?} {:?}", query.sort, query.order);
            }
            assert_eq!(after.0, expected(&medias, query));
        }
        assert!(
            plan(&conn, &default, 0)
                .iter()
                .all(|s| !s.contains("TEMP B-TREE"))
        );
    }

    #[test]
    fn a_copy_of_an_older_version_needs_an_update_before_it_opens() {
        let dir = crate::mirror::tests::TempDir::new();
        let path = dir.0.join("mirror.db");
        // No copy yet: created at once.
        assert!(!needs_update(&path));
        {
            let mut conn = Connection::open(&path).unwrap();
            let tx = conn.transaction().unwrap();
            for sql in &MIGRATIONS[..SCHEMA_VERSION - 1] {
                tx.execute_batch(sql).unwrap();
            }
            tx.pragma_update(None, "user_version", (SCHEMA_VERSION - 1) as i64)
                .unwrap();
            tx.commit().unwrap();
        }
        assert!(needs_update(&path));
        // Opened: brought up to date, nothing more to do.
        drop(SqliteStore::open(&path).unwrap());
        assert!(!needs_update(&path));
        // Not a database: opening it tells why.
        let junk = dir.0.join("junk.db");
        std::fs::write(&junk, b"not a database at all").unwrap();
        assert!(!needs_update(&junk));
    }

    /// Pages of 360 in a library of 70,000 medias (~1 KB of JSON each), before and after
    /// the sort indexes, in a temporary file. Run with
    /// `cargo test --release --all-features media_pages_timings -- --ignored --nocapture`.
    #[test]
    #[ignore = "timings, takes a minute"]
    fn media_pages_timings() {
        struct TempDir(std::path::PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let dir = TempDir(
            std::env::temp_dir().join(format!("redseat-api-media-pages-{}", std::process::id())),
        );
        std::fs::create_dir_all(&dir.0).unwrap();
        let mut conn = Connection::open(dir.0.join("mirror.db")).unwrap();
        configure(&conn).unwrap();
        schema(&mut conn, 1);

        let mut numbers = Numbers(0x2545_f491_4f6c_dd1d);
        let start = 1_500_000_000_000;
        let medias: Vec<TestMedia> = (0..70_000)
            .map(|i| {
                // One photo a second or so over ~3 years, a few bursts with the same second.
                let created = start + (numbers.next(100_000_000) as i64) * 1000;
                TestMedia {
                    id: numbers.id(),
                    kind: if i % 3 == 0 { "video" } else { "photo" },
                    name: format!("IMG_{:05}.JPG", numbers.next(100_000)),
                    created: Some(created),
                    added: Some(created + 3_600_000),
                    modified: created + 7_200_000,
                    rating: [None, None, Some(3.0), Some(5.0)][numbers.next(4) as usize],
                    size: Some(numbers.next(20_000_000) as i64),
                    duration: None,
                }
            })
            .collect();
        let tx = conn.transaction().unwrap();
        insert(&tx, &medias, 750);
        tx.commit().unwrap();
        let data: i64 = conn
            .query_row(
                "SELECT CAST(AVG(LENGTH(data)) AS INTEGER) FROM medias",
                [],
                |r| r.get(0),
            )
            .unwrap();
        println!("70000 medias, {data} bytes of JSON each on average");

        let cases = [
            query(&RsSort::Created, &SqlOrder::DESC, &[]),
            query(&RsSort::Created, &SqlOrder::ASC, &[]),
            query(&RsSort::Created, &SqlOrder::DESC, &[FileType::Video]),
            query(&RsSort::Modified, &SqlOrder::DESC, &[]),
            query(&RsSort::Name, &SqlOrder::ASC, &[]),
            query(&RsSort::Rating, &SqlOrder::DESC, &[]),
            query(&RsSort::Rating, &SqlOrder::ASC, &[]),
            query(&RsSort::Size, &SqlOrder::DESC, &[]),
        ];
        let time = |conn: &Connection| -> Vec<String> {
            cases
                .iter()
                .map(|q| {
                    let total = medias
                        .iter()
                        .filter(|m| q.types.is_empty() || m.kind == "video")
                        .count();
                    let page = MediaQuery {
                        limit: Some(360),
                        ..q.clone()
                    };
                    let timings: Vec<String> = [0, total / 2, total - 360]
                        .into_iter()
                        .map(|offset| {
                            let mut best = Duration::MAX;
                            for _ in 0..3 {
                                let begin = Instant::now();
                                let read = read_medias(conn, LIB, &page, &[], offset).unwrap();
                                best = best.min(begin.elapsed());
                                assert_eq!(read.len(), 360);
                            }
                            format!("{offset:>6}: {:>7.1} ms", best.as_secs_f64() * 1000.0)
                        })
                        .collect();
                    format!(
                        "{:<34} {}",
                        format!("{:?} {:?} {:?}", q.sort, q.order, q.types),
                        timings.join("  ")
                    )
                })
                .collect()
        };

        println!("\nBefore (schema 1)");
        let before = time(&conn);
        before.iter().for_each(|line| println!("{line}"));

        let begin = Instant::now();
        migrate(&mut conn).unwrap();
        println!(
            "\nMigration to schema {SCHEMA_VERSION}: {:.1} s",
            begin.elapsed().as_secs_f64()
        );
        println!("\nAfter (schema {SCHEMA_VERSION})");
        time(&conn).iter().for_each(|line| println!("{line}"));
    }

    /// Medias with a position, for the map cells and the area filter: in their JSON,
    /// and in the position columns once the copy has them (schema 8).
    fn insert_positions(conn: &Connection) {
        for (id, kind, position, created) in [
            ("paris-1", "photo", Some((48.85, 2.35)), 1_000),
            ("paris-2", "photo", Some((48.86, 2.34)), 2_000),
            ("new-york", "video", Some((40.7, -74.0)), 3_000),
            ("fiji", "photo", Some((-17.7, 178.0)), 4_000),
            ("samoa", "photo", Some((-14.3, -170.7)), 5_000),
            ("nowhere", "photo", None, 6_000),
        ] {
            let mut data = json!({"id": id, "name": id, "type": kind, "mimetype": "image/jpeg", "created": created});
            if let Some((lat, long)) = position {
                data["lat"] = json!(lat);
                data["long"] = json!(long);
            }
            conn.execute(
                "INSERT INTO medias (library, id, type, name, created, added, modified, gen, data) \
                 VALUES (?1, ?2, ?3, ?2, ?4, 0, 0, 1, ?5)",
                params![LIB, id, kind, created, data.to_string()],
            )
            .unwrap();
            set_position(conn, id, position);
        }
    }

    /// What `write_media` writes in the position columns, from schema 8.
    fn set_position(conn: &Connection, id: &str, position: Option<(f64, f64)>) {
        let has_columns: bool = conn
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('medias') WHERE name = 'lat'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        if has_columns {
            conn.execute(
                "UPDATE medias SET lat = ?1, long = ?2 WHERE id = ?3",
                params![position.map(|p| p.0), position.map(|p| p.1), id],
            )
            .unwrap();
        }
    }

    #[test]
    fn map_cells_group_the_medias_with_a_position() {
        let conn = database(SCHEMA_VERSION);
        insert_positions(&conn);
        let cells = read_media_geo(&conn, LIB, &MediaQuery::default(), &[], 1.0).unwrap();
        assert_eq!(cells.len(), 4, "{cells:?}");
        // The most crowded first, its cover the most recent media.
        assert_eq!((cells[0].count, cells[0].media.as_str()), (2, "paris-2"));
        assert!((cells[0].lat - 48.855).abs() < 1e-9);
        assert!((cells[0].long - 2.345).abs() < 1e-9);
        assert_eq!(cells.iter().map(|c| c.count).sum::<u64>(), 5);

        let videos = MediaQuery {
            types: vec![crate::types::media::FileType::Video],
            ..Default::default()
        };
        let cells = read_media_geo(&conn, LIB, &videos, &[], 1.0).unwrap();
        assert_eq!(cells.len(), 1);
        assert_eq!(cells[0].media, "new-york");
    }

    #[test]
    fn an_area_may_cross_the_180th_meridian() {
        let conn = database(SCHEMA_VERSION);
        insert_positions(&conn);
        let area = |gps_square: Vec<f64>| MediaQuery {
            gps_square,
            ..Default::default()
        };
        // West 170, east -160: across the Pacific.
        let pacific = area(vec![170.0, -30.0, -160.0, 0.0]);
        let mut found = ids(&read_medias(&conn, LIB, &pacific, &[], 0).unwrap());
        found.sort();
        assert_eq!(found, ["fiji", "samoa"]);
        let cells = read_media_geo(&conn, LIB, &pacific, &[], 10.0).unwrap();
        assert_eq!(cells.iter().map(|c| c.count).sum::<u64>(), 2);
        // The same longitudes the other way round: everything else in those latitudes.
        let rest = area(vec![-160.0, 30.0, 170.0, 60.0]);
        let mut found = ids(&read_medias(&conn, LIB, &rest, &[], 0).unwrap());
        found.sort();
        assert_eq!(found, ["new-york", "paris-1", "paris-2"]);
        // A value that is not a finite number: nothing, not half the world.
        let broken = area(vec![f64::NAN, -90.0, 10.0, 90.0]);
        assert!(read_medias(&conn, LIB, &broken, &[], 0).unwrap().is_empty());
    }

    #[test]
    fn the_edges_of_the_world_go_to_its_last_cells() {
        let conn = database(SCHEMA_VERSION);
        for (id, lat, long) in [
            ("north-east", 90.0, 180.0),
            ("near-north-east", 89.5, 179.5),
            ("south-west", -90.0, -180.0),
            ("past-south-west", -90.5, -180.5),
        ] {
            let data = json!({"id": id, "name": id, "type": "photo", "mimetype": "image/jpeg", "lat": lat, "long": long});
            conn.execute(
                "INSERT INTO medias (library, id, type, name, added, modified, gen, data) \
                 VALUES (?1, ?2, 'photo', ?2, 0, 0, 1, ?3)",
                params![LIB, id, data.to_string()],
            )
            .unwrap();
            set_position(&conn, id, Some((lat, long)));
        }
        let cells = read_media_geo(&conn, LIB, &MediaQuery::default(), &[], 1.0).unwrap();
        let counts: Vec<u64> = cells.iter().map(|c| c.count).collect();
        assert_eq!(counts, [2, 2], "{cells:?}");
        // The largest cell, 180 degrees: the western and the eastern halves.
        let cells = read_media_geo(&conn, LIB, &MediaQuery::default(), &[], 180.0).unwrap();
        assert_eq!(cells.len(), 2, "{cells:?}");
    }

    #[test]
    fn map_cells_and_areas_read_the_index_alone() {
        let conn = database(SCHEMA_VERSION);
        insert_positions(&conn);
        let explain = |sql: String, values: Vec<SqlValue>| -> Vec<String> {
            let mut statement = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
            statement
                .query_map(params_from_iter(values), |row| row.get::<_, String>(3))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap()
        };
        for gps_square in [
            vec![],
            vec![-10.0, 40.0, 10.0, 60.0],
            vec![170.0, -30.0, -160.0, 0.0],
        ] {
            let query = MediaQuery {
                gps_square: gps_square.clone(),
                ..Default::default()
            };
            let (filter, values) = media_where(LIB, &query, &[], false);
            let plan = explain(
                format!(
                    "SELECT AVG(m.lat), AVG(m.long), COUNT(*), m.id, MAX(COALESCE(m.created, m.added, 0)) \
                     FROM medias m {filter} AND m.lat IS NOT NULL AND m.long IS NOT NULL \
                     GROUP BY CAST(m.lat AS INTEGER), CAST(m.long AS INTEGER)"
                ),
                values.clone(),
            );
            assert!(
                plan.iter()
                    .any(|step| step.contains("COVERING INDEX medias_position")),
                "map cells {gps_square:?}: {plan:?}"
            );
            if !gps_square.is_empty() {
                let plan = explain(format!("SELECT COUNT(*) FROM medias m {filter}"), values);
                assert!(
                    plan.iter()
                        .any(|step| step.contains("COVERING INDEX medias_position")),
                    "count {gps_square:?}: {plan:?}"
                );
            }
        }
    }

    #[test]
    fn a_copy_of_the_previous_version_gets_its_positions() {
        let mut conn = database(7);
        insert_positions(&conn);
        // Not a number: no position.
        let data = json!({"id": "broken", "name": "broken", "type": "photo", "mimetype": "image/jpeg", "lat": "abc", "long": {}});
        conn.execute(
            "INSERT INTO medias (library, id, type, name, added, modified, gen, data) \
             VALUES (?1, 'broken', 'photo', 'broken', 0, 0, 1, ?2)",
            params![LIB, data.to_string()],
        )
        .unwrap();
        migrate(&mut conn).unwrap();
        let cells = read_media_geo(&conn, LIB, &MediaQuery::default(), &[], 1.0).unwrap();
        assert_eq!(cells.len(), 4, "{cells:?}");
        assert_eq!((cells[0].count, cells[0].media.as_str()), (2, "paris-2"));
        assert_eq!(cells.iter().map(|c| c.count).sum::<u64>(), 5);
    }

    /// Migration 11: the photo backup's tables, and the id in the origins of the medias
    /// there, then of those written.
    #[test]
    fn a_copy_of_the_previous_version_finds_medias_by_origin() {
        let mut conn = database(10);
        let media = |id: &str, modified: i64, origin: serde_json::Value| {
            json!({"id": id, "name": id, "type": "photo", "mimetype": "image/jpeg",
                "added": 0, "modified": modified, "origin": origin})
        };
        let origin = |id: &str| json!({"platform": "ios", "type": null, "id": id, "file": "a.jpg"});
        for item in [
            media("m1", 1, origin("p1")),
            media("m2", 1, serde_json::Value::Null),
            media("m3", 1, json!({"id": 5})),
        ] {
            conn.execute(
                "INSERT INTO medias (library, id, type, name, added, modified, gen, data) \
                 VALUES (?1, ?2, 'photo', '', 0, 1, 1, ?3)",
                params![LIB, item["id"].as_str(), item.to_string()],
            )
            .unwrap();
        }
        migrate(&mut conn).unwrap();
        let found = |conn: &Connection, id: &str| -> Vec<String> {
            let found = photos::medias_of_origin(conn, LIB, id).unwrap();
            assert!(found.iter().all(|m| m.platform.as_deref() == Some("ios")));
            found.into_iter().map(|m| m.media).collect()
        };
        assert_eq!(found(&conn, "p1"), ["m1"]);
        let ids: i64 =
            (conn.query_row("SELECT COUNT(origin_id) FROM medias", [], |r| r.get(0))).unwrap();
        assert_eq!(ids, 1);
        assert!(photos::libraries(&conn).unwrap().is_empty());

        let written = |conn: &mut Connection, item: serde_json::Value| {
            let changes = Changes {
                medias: vec![serde_json::from_value(item).unwrap()],
                ..Default::default()
            };
            let tx = conn.transaction().unwrap();
            apply_changes(&tx, LIB, 2, changes).unwrap();
            tx.commit().unwrap();
        };
        written(&mut conn, media("m2", 2, origin("p1")));
        written(&mut conn, media("m1", 2, origin("p2")));
        assert_eq!(found(&conn, "p1"), ["m2"]);
        assert_eq!(found(&conn, "p2"), ["m1"]);
    }
}
