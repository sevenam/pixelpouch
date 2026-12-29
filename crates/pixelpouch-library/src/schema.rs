//! Versioned schema migrations for the index database.
//!
//! The schema version lives in SQLite's `user_version` pragma. Each entry of
//! [`MIGRATIONS`] moves the database up by one version and runs in its own
//! transaction, so a crash halfway leaves the database at the last version
//! that completed. Migrations are append-only: never edit one that has
//! shipped, add a new one instead.

use rusqlite::{Connection, TransactionBehavior};

use crate::{Error, Result, db_err};

/// Migration `i` takes the schema from version `i` to version `i + 1`.
const MIGRATIONS: &[&str] = &[
    // 1: screenshots. Categories and tags (#15) and full-text search (#16)
    // add their own tables in later migrations.
    "
    CREATE TABLE screenshots (
        id           INTEGER PRIMARY KEY,
        -- Relative to the library root, with '/' between components.
        path         TEXT    NOT NULL UNIQUE,
        -- Milliseconds since the Unix epoch, UTC.
        captured_at  INTEGER NOT NULL,
        width        INTEGER NOT NULL,
        height       INTEGER NOT NULL,
        file_size    INTEGER NOT NULL,
        source_app   TEXT,
        window_title TEXT,
        capture_mode TEXT    NOT NULL,
        -- BLAKE3 of the file's bytes, lowercase hex.
        content_hash TEXT    NOT NULL,
        favourite    INTEGER NOT NULL DEFAULT 0 CHECK (favourite IN (0, 1)),
        -- Milliseconds since the Unix epoch, UTC; NULL until edited.
        edited_at    INTEGER
    ) STRICT;
    -- Newest first is how the library is browsed; id breaks ties.
    CREATE INDEX screenshots_by_time ON screenshots (captured_at DESC, id DESC);
    CREATE INDEX screenshots_by_hash ON screenshots (content_hash);
    ",
    // 2: the other orders the library can be browsed in (#14). Each index
    // ends in the columns that break ties, so an order and its reverse are
    // both one index scan. `name` is the file name, the part of the path
    // after the last '/'; it is stored because working it out in SQL is
    // slow, and grouped orders need it for every row.
    "
    ALTER TABLE screenshots ADD COLUMN name TEXT NOT NULL DEFAULT '';
    UPDATE screenshots SET name = substr(path, length(rtrim(path, replace(path, '/', ''))) + 1);
    CREATE INDEX screenshots_by_app
        ON screenshots (source_app COLLATE NOCASE, captured_at, id);
    CREATE INDEX screenshots_by_edit
        ON screenshots (coalesce(edited_at, captured_at), id);
    CREATE INDEX screenshots_by_name ON screenshots (name COLLATE NOCASE, id);
    CREATE INDEX screenshots_by_size ON screenshots (file_size, id);
    -- Favourites are few, so the filter reads them alone and sorts them.
    CREATE INDEX screenshots_favourites ON screenshots (favourite);
    ",
    // 3: categories and tags (#15). A screenshot has at most one category
    // and any number of tags. `uid` is the stable name sidecars and
    // `labels.json` use, so renaming one rewrites nothing but that file.
    // `label_replacements` remembers categories and tags that were merged
    // into another (`replaced_by`) or deleted (NULL), so a sidecar that
    // still names one is read correctly after an index rebuild.
    "
    CREATE TABLE categories (
        id    INTEGER PRIMARY KEY,
        uid   TEXT    NOT NULL UNIQUE,
        name  TEXT    NOT NULL UNIQUE COLLATE NOCASE,
        -- 0xRRGGBB.
        color INTEGER NOT NULL
    ) STRICT;
    CREATE TABLE tags (
        id    INTEGER PRIMARY KEY,
        uid   TEXT    NOT NULL UNIQUE,
        name  TEXT    NOT NULL UNIQUE COLLATE NOCASE,
        color INTEGER NOT NULL
    ) STRICT;
    ALTER TABLE screenshots ADD COLUMN category_id INTEGER
        REFERENCES categories (id) ON DELETE SET NULL;
    CREATE INDEX screenshots_by_category ON screenshots (category_id, captured_at, id);
    CREATE TABLE screenshot_tags (
        tag_id        INTEGER NOT NULL REFERENCES tags (id) ON DELETE CASCADE,
        screenshot_id INTEGER NOT NULL REFERENCES screenshots (id) ON DELETE CASCADE,
        PRIMARY KEY (tag_id, screenshot_id)
    ) STRICT, WITHOUT ROWID;
    CREATE INDEX screenshot_tags_by_screenshot ON screenshot_tags (screenshot_id, tag_id);
    -- Captures from this app go into this category.
    CREATE TABLE category_rules (
        source_app  TEXT    NOT NULL PRIMARY KEY COLLATE NOCASE,
        category_id INTEGER NOT NULL REFERENCES categories (id) ON DELETE CASCADE
    ) STRICT;
    CREATE TABLE label_replacements (
        uid         TEXT NOT NULL PRIMARY KEY,
        replaced_by TEXT
    ) STRICT;
    ",
    // 4: full-text search (#16). `screenshot_search` indexes the row of
    // `search_rows` for each screenshot, by its id; it keeps no copy of the
    // text. The triggers index a screenshot again whenever something in its
    // row changes. They delete and insert rather than INSERT OR REPLACE,
    // because the conflict clause of the statement that fires a trigger
    // overrides the ones inside it. `screenshot_texts` holds what is
    // written on (#22) or recognised in (#17) a screenshot.
    "
    CREATE TABLE screenshot_texts (
        screenshot_id INTEGER PRIMARY KEY REFERENCES screenshots (id) ON DELETE CASCADE,
        annotations   TEXT,
        ocr           TEXT
    ) STRICT;
    CREATE VIEW search_rows (
        id, tag_names, category_name, app, title, file_name, annotation_text, ocr_text
    ) AS
        SELECT s.id,
               (SELECT group_concat(t.name, ' | ') FROM screenshot_tags st
                JOIN tags t ON t.id = st.tag_id WHERE st.screenshot_id = s.id),
               (SELECT c.name FROM categories c WHERE c.id = s.category_id),
               s.source_app, s.window_title, s.name, x.annotations, x.ocr
        FROM screenshots s LEFT JOIN screenshot_texts x ON x.screenshot_id = s.id;
    -- Changing the columns means changing the weights in `search::RELEVANCE`.
    CREATE VIRTUAL TABLE screenshot_search USING fts5(
        tag_names, category_name, app, title, file_name, annotation_text, ocr_text,
        content = '', contentless_delete = 1, prefix = '1 2 3',
        tokenize = 'unicode61 remove_diacritics 2'
    );
    INSERT INTO screenshot_search (rowid, tag_names, category_name, app, title, file_name,
                                   annotation_text, ocr_text)
        SELECT * FROM search_rows;

    CREATE TRIGGER search_screenshot_added AFTER INSERT ON screenshots BEGIN
        INSERT INTO screenshot_search (rowid, tag_names, category_name, app, title, file_name,
                                       annotation_text, ocr_text)
            SELECT * FROM search_rows WHERE id = new.id;
    END;
    CREATE TRIGGER search_screenshot_changed
        AFTER UPDATE OF name, source_app, window_title, category_id ON screenshots BEGIN
        DELETE FROM screenshot_search WHERE rowid = old.id;
        INSERT INTO screenshot_search (rowid, tag_names, category_name, app, title, file_name,
                                       annotation_text, ocr_text)
            SELECT * FROM search_rows WHERE id = new.id;
    END;
    CREATE TRIGGER search_screenshot_deleted AFTER DELETE ON screenshots BEGIN
        DELETE FROM screenshot_search WHERE rowid = old.id;
    END;
    CREATE TRIGGER search_tag_added AFTER INSERT ON screenshot_tags BEGIN
        DELETE FROM screenshot_search WHERE rowid = new.screenshot_id;
        INSERT INTO screenshot_search (rowid, tag_names, category_name, app, title, file_name,
                                       annotation_text, ocr_text)
            SELECT * FROM search_rows WHERE id = new.screenshot_id;
    END;
    -- Also when the tag itself is deleted, or the screenshot, which then
    -- has no row to index.
    CREATE TRIGGER search_tag_removed AFTER DELETE ON screenshot_tags BEGIN
        DELETE FROM screenshot_search WHERE rowid = old.screenshot_id;
        INSERT INTO screenshot_search (rowid, tag_names, category_name, app, title, file_name,
                                       annotation_text, ocr_text)
            SELECT * FROM search_rows WHERE id = old.screenshot_id;
    END;
    CREATE TRIGGER search_tag_renamed AFTER UPDATE OF name ON tags BEGIN
        DELETE FROM screenshot_search
            WHERE rowid IN (SELECT screenshot_id FROM screenshot_tags WHERE tag_id = new.id);
        INSERT INTO screenshot_search (rowid, tag_names, category_name, app, title, file_name,
                                       annotation_text, ocr_text)
            SELECT * FROM search_rows
            WHERE id IN (SELECT screenshot_id FROM screenshot_tags WHERE tag_id = new.id);
    END;
    CREATE TRIGGER search_category_renamed AFTER UPDATE OF name ON categories BEGIN
        DELETE FROM screenshot_search
            WHERE rowid IN (SELECT id FROM screenshots WHERE category_id = new.id);
        INSERT INTO screenshot_search (rowid, tag_names, category_name, app, title, file_name,
                                       annotation_text, ocr_text)
            SELECT * FROM search_rows
            WHERE id IN (SELECT id FROM screenshots WHERE category_id = new.id);
    END;
    CREATE TRIGGER search_text_added AFTER INSERT ON screenshot_texts BEGIN
        DELETE FROM screenshot_search WHERE rowid = new.screenshot_id;
        INSERT INTO screenshot_search (rowid, tag_names, category_name, app, title, file_name,
                                       annotation_text, ocr_text)
            SELECT * FROM search_rows WHERE id = new.screenshot_id;
    END;
    CREATE TRIGGER search_text_changed AFTER UPDATE ON screenshot_texts BEGIN
        DELETE FROM screenshot_search WHERE rowid = new.screenshot_id;
        INSERT INTO screenshot_search (rowid, tag_names, category_name, app, title, file_name,
                                       annotation_text, ocr_text)
            SELECT * FROM search_rows WHERE id = new.screenshot_id;
    END;
    ",
    // 5: the text recognised in a screenshot, with where each word is (#17):
    // JSON, an array for each line, of `[word, left, top, width, height]` in
    // pixels. Without a row it wasn't recognised yet; `[]` means there is no
    // text. The text alone also goes to `screenshot_texts`, to be searched.
    "
    CREATE TABLE screenshot_ocr (
        screenshot_id INTEGER PRIMARY KEY REFERENCES screenshots (id) ON DELETE CASCADE,
        words         TEXT NOT NULL
    ) STRICT;
    ",
    // 6: library maintenance (#18). `modified_at` is the file's modification
    // time when it was read, in milliseconds since the Unix epoch, so a
    // rescan reads only the files that changed; NULL until a rescan has seen
    // it. `in_sidecar` is whether the sidecar holds everything the index
    // knows about the screenshot; a rescan writes those that don't.
    "
    ALTER TABLE screenshots ADD COLUMN modified_at INTEGER;
    ALTER TABLE screenshots ADD COLUMN in_sidecar INTEGER NOT NULL DEFAULT 0
        CHECK (in_sidecar IN (0, 1));
    CREATE INDEX screenshots_not_in_sidecar ON screenshots (id) WHERE in_sidecar = 0;
    ",
    // 7: notes about a screenshot (#75). They are searched as one with the
    // text written on it, so the full-text index stays as it is.
    "
    ALTER TABLE screenshot_texts ADD COLUMN note TEXT;
    DROP VIEW search_rows;
    CREATE VIEW search_rows (
        id, tag_names, category_name, app, title, file_name, annotation_text, ocr_text
    ) AS
        SELECT s.id,
               (SELECT group_concat(t.name, ' | ') FROM screenshot_tags st
                JOIN tags t ON t.id = st.tag_id WHERE st.screenshot_id = s.id),
               (SELECT c.name FROM categories c WHERE c.id = s.category_id),
               s.source_app, s.window_title, s.name,
               coalesce(x.annotations || ' | ' || x.note, x.annotations, x.note), x.ocr
        FROM screenshots s LEFT JOIN screenshot_texts x ON x.screenshot_id = s.id;
    ",
    // 8: videos (#149), which are in the same table. `duration_ms` is how long
    // one is, or 0 if its file doesn't say; NULL for a screenshot.
    "
    ALTER TABLE screenshots ADD COLUMN duration_ms INTEGER;
    ",
];

/// The schema version this build creates and understands.
#[allow(clippy::cast_possible_truncation)] // a handful of migrations
pub const SCHEMA_VERSION: u32 = MIGRATIONS.len() as u32;

/// Reads the schema version of a database.
pub fn version(conn: &Connection) -> Result<u32> {
    conn.pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(db_err)
}

/// Brings the database up to [`SCHEMA_VERSION`].
///
/// Refuses a database from a newer PixelPouch instead of guessing at a
/// schema it does not know.
pub fn migrate(conn: &mut Connection) -> Result<()> {
    migrate_to(conn, MIGRATIONS)
}

fn migrate_to(conn: &mut Connection, migrations: &[&str]) -> Result<()> {
    #[allow(clippy::cast_possible_truncation)]
    let latest = migrations.len() as u32;
    loop {
        // IMMEDIATE takes the write lock up front, so two connections
        // opening the same library at once don't both run a migration.
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_err)?;
        let current = version(&tx)?;
        if current > latest {
            return Err(Error::NewerSchema {
                found: current,
                supported: latest,
            });
        }
        if current == latest {
            return Ok(());
        }
        tx.execute_batch(migrations[current as usize])
            .map_err(db_err)?;
        tx.pragma_update(None, "user_version", current + 1)
            .map_err(db_err)?;
        tx.commit().map_err(db_err)?;
        tracing::info!(version = current + 1, "library index migrated");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const V1: &str = "CREATE TABLE a (x INTEGER);";
    const V2: &str = "ALTER TABLE a ADD COLUMN y TEXT; CREATE TABLE b (z INTEGER);";

    fn columns(conn: &Connection, table: &str) -> Vec<String> {
        let mut stmt = conn
            .prepare(&format!("SELECT name FROM pragma_table_info('{table}')"))
            .expect("prepare");
        stmt.query_map([], |row| row.get(0))
            .expect("query")
            .collect::<rusqlite::Result<_>>()
            .expect("rows")
    }

    #[test]
    fn fresh_database_gets_the_latest_schema() {
        let mut conn = Connection::open_in_memory().expect("open");
        migrate(&mut conn).expect("migrate");
        assert_eq!(version(&conn).expect("version"), SCHEMA_VERSION);
        assert!(columns(&conn, "screenshots").contains(&"content_hash".to_owned()));
    }

    #[test]
    fn migrating_twice_changes_nothing() {
        let mut conn = Connection::open_in_memory().expect("open");
        migrate(&mut conn).expect("first");
        migrate(&mut conn).expect("second");
        assert_eq!(version(&conn).expect("version"), SCHEMA_VERSION);
    }

    #[test]
    fn older_database_is_upgraded_step_by_step() {
        let mut conn = Connection::open_in_memory().expect("open");
        migrate_to(&mut conn, &[V1]).expect("v1");
        conn.execute("INSERT INTO a (x) VALUES (7)", [])
            .expect("insert");
        migrate_to(&mut conn, &[V1, V2]).expect("v2");
        assert_eq!(version(&conn).expect("version"), 2);
        assert_eq!(columns(&conn, "a"), ["x", "y"]);
        assert_eq!(columns(&conn, "b"), ["z"]);
        let x: i64 = conn
            .query_row("SELECT x FROM a", [], |r| r.get(0))
            .expect("kept data");
        assert_eq!(x, 7);
    }

    #[test]
    fn file_names_are_filled_in_for_an_older_library() {
        let mut conn = Connection::open_in_memory().expect("open");
        migrate_to(&mut conn, &MIGRATIONS[..1]).expect("v1");
        for path in ["2026/01/2026-01-02_10-00-00_Code.png", "loose.png"] {
            conn.execute(
                "INSERT INTO screenshots (path, captured_at, width, height, file_size, \
                 capture_mode, content_hash) VALUES (?1, 0, 1, 1, 1, 'region', ?1)",
                [path],
            )
            .expect("insert");
        }
        migrate(&mut conn).expect("migrate");
        let mut stmt = conn
            .prepare("SELECT name FROM screenshots ORDER BY id")
            .expect("prepare");
        let names: Vec<String> = stmt
            .query_map([], |r| r.get(0))
            .expect("query")
            .collect::<rusqlite::Result<_>>()
            .expect("rows");
        assert_eq!(names, ["2026-01-02_10-00-00_Code.png", "loose.png"]);
    }

    #[test]
    fn texts_of_an_older_library_are_still_found() {
        let mut conn = Connection::open_in_memory().expect("open");
        migrate_to(&mut conn, &MIGRATIONS[..6]).expect("v6");
        conn.execute_batch(
            "INSERT INTO screenshots (id, path, captured_at, width, height, file_size, \
             capture_mode, content_hash) VALUES (1, 'a.png', 0, 1, 1, 1, 'region', 'a');
             INSERT INTO screenshot_texts VALUES (1, 'arrow', 'recognised');",
        )
        .expect("insert");
        migrate(&mut conn).expect("migrate");
        let found = |word: &str| -> i64 {
            conn.query_row(
                "SELECT count(*) FROM screenshot_search WHERE screenshot_search MATCH ?1",
                [word],
                |r| r.get(0),
            )
            .expect("search")
        };
        assert_eq!(found("arrow recognised"), 1);
        conn.execute("UPDATE screenshot_texts SET note = 'mine'", [])
            .expect("note");
        assert_eq!(found("arrow recognised mine"), 1);
    }

    #[test]
    fn failed_migration_leaves_the_last_good_version() {
        let mut conn = Connection::open_in_memory().expect("open");
        let broken = "CREATE TABLE c (q INTEGER); THIS IS NOT SQL;";
        assert!(migrate_to(&mut conn, &[V1, broken]).is_err());
        assert_eq!(version(&conn).expect("version"), 1);
        assert!(columns(&conn, "c").is_empty(), "rolled back");
    }

    #[test]
    fn newer_database_is_refused() {
        let mut conn = Connection::open_in_memory().expect("open");
        conn.pragma_update(None, "user_version", SCHEMA_VERSION + 1)
            .expect("set version");
        assert!(matches!(
            migrate(&mut conn),
            Err(Error::NewerSchema { found, supported })
                if found == SCHEMA_VERSION + 1 && supported == SCHEMA_VERSION
        ));
    }
}
