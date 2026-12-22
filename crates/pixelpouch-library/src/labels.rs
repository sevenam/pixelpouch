//! Categories and tags: how the user organises the library.
//!
//! A screenshot has at most one category, shown like a folder in the
//! sidebar, and any number of tags. Both are [`Label`]s, told apart by
//! their [`Kind`], and are made, renamed, recoloured, merged and deleted
//! the same way. A [`Rule`] puts every capture from a source app in a
//! category.
//!
//! The index holds them for browsing; they are also written to the
//! library folder so an index rebuild keeps them. What each one is called
//! (and which were merged or deleted) is in `.pixelpouch/labels.json`,
//! written in the same step as the index changes; which ones a screenshot
//! has is in its [`sidecar`](crate::sidecar). A change to one category or
//! tag (renaming, recolouring, merging, deleting) is one transaction in
//! the index plus one atomic rewrite of `labels.json`, however many
//! screenshots it affects.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OptionalExtension as _, Transaction, params};
use serde::{Deserialize, Serialize};

use crate::sidecar::{self, CaptureInfo, LabelRef, Sidecar};
use crate::{Error, INDEX_DIR, Library, Result, db_err, layout};

/// A colour, as red, green and blue.
pub type Rgb = [u8; 3];

/// Colours new categories and tags get, in turn.
pub const PALETTE: [Rgb; 10] = [
    [0x3b, 0x82, 0xf6],
    [0x22, 0xc5, 0x5e],
    [0xf5, 0x9e, 0x0b],
    [0xef, 0x44, 0x44],
    [0xa8, 0x55, 0xf7],
    [0x14, 0xb8, 0xa6],
    [0xec, 0x48, 0x99],
    [0x84, 0xcc, 0x16],
    [0xf9, 0x73, 0x16],
    [0x64, 0x74, 0x8b],
];

/// Longest name, in characters.
const MAX_NAME_CHARS: usize = 80;
/// File in [`INDEX_DIR`] that names every category and tag.
pub const DEFINITIONS_FILE: &str = "labels.json";
/// Well under SQLite's limit on parameters.
const CHUNK: usize = 900;

/// Categories or tags.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Category,
    Tag,
}

impl Kind {
    fn table(self) -> &'static str {
        match self {
            Self::Category => "categories",
            Self::Tag => "tags",
        }
    }

    /// "category" or "tag".
    #[must_use]
    pub fn noun(self) -> &'static str {
        match self {
            Self::Category => "category",
            Self::Tag => "tag",
        }
    }

    fn not_found(self, id: i64) -> Error {
        Error::LabelNotFound {
            kind: self.noun(),
            id,
        }
    }
}

/// A category or a tag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Label {
    pub id: i64,
    /// Stable id, the same across index rebuilds; sidecars use it.
    pub uid: String,
    pub name: String,
    pub color: Rgb,
    /// How many screenshots have it.
    pub count: u64,
}

/// Captures from `source_app` (ignoring case) go into `category`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    pub source_app: String,
    pub category: i64,
}

/// What [`Library::restore_labels`] found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RestoreReport {
    pub categories: usize,
    pub tags: usize,
    /// Screenshots that got a category or tags back.
    pub screenshots: usize,
    /// Sidecars that could not be read.
    pub unreadable: usize,
}

/// A name with its spaces tidied: no blanks at either end, single spaces
/// inside, and not too long.
pub fn clean_name(name: &str) -> Result<String> {
    let name: String = name
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(MAX_NAME_CHARS)
        .collect();
    let name = name.trim_end().to_owned();
    if name.is_empty() {
        Err(Error::EmptyName)
    } else {
        Ok(name)
    }
}

fn to_int(c: Rgb) -> i64 {
    (i64::from(c[0]) << 16) | (i64::from(c[1]) << 8) | i64::from(c[2])
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn from_int(v: i64) -> Rgb {
    [(v >> 16) as u8, (v >> 8) as u8, v as u8]
}

fn to_hex(c: Rgb) -> String {
    format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2])
}

fn from_hex(s: &str) -> Option<Rgb> {
    let s = s.strip_prefix('#')?;
    if s.len() != 6 {
        return None;
    }
    let v = u32::from_str_radix(s, 16).ok()?;
    Some(from_int(i64::from(v)))
}

fn count(n: i64) -> u64 {
    n.try_into().unwrap_or_default()
}

/// `labels.json`: what every category and tag is called, which were
/// replaced, and the rules.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Definitions {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    categories: Vec<Definition>,
    #[serde(default)]
    tags: Vec<Definition>,
    /// Merged into another (its uid) or deleted (null).
    #[serde(default)]
    replaced: BTreeMap<String, Option<String>>,
    #[serde(default)]
    rules: Vec<RuleDefinition>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Definition {
    id: String,
    name: String,
    color: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct RuleDefinition {
    source_app: String,
    /// The category's uid.
    category: String,
}

fn definitions_path(root: &Path) -> PathBuf {
    root.join(INDEX_DIR).join(DEFINITIONS_FILE)
}

/// Writes `labels.json` from the index as `conn` sees it.
pub(crate) fn write_definitions(conn: &Connection, root: &Path) -> Result<()> {
    let list = |kind: Kind| -> Result<Vec<Definition>> {
        let mut stmt = conn
            .prepare_cached(&format!(
                "SELECT uid, name, color FROM {} ORDER BY name COLLATE NOCASE",
                kind.table()
            ))
            .map_err(db_err)?;
        stmt.query_map([], |r| {
            Ok(Definition {
                id: r.get(0)?,
                name: r.get(1)?,
                color: to_hex(from_int(r.get(2)?)),
            })
        })
        .map_err(db_err)?
        .collect::<rusqlite::Result<_>>()
        .map_err(db_err)
    };
    let mut stmt = conn
        .prepare_cached("SELECT uid, replaced_by FROM label_replacements")
        .map_err(db_err)?;
    let replaced = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .map_err(db_err)?
        .collect::<rusqlite::Result<_>>()
        .map_err(db_err)?;
    let mut stmt = conn
        .prepare_cached(
            "SELECT r.source_app, c.uid FROM category_rules r \
             JOIN categories c ON c.id = r.category_id ORDER BY r.source_app",
        )
        .map_err(db_err)?;
    let rules = stmt
        .query_map([], |r| {
            Ok(RuleDefinition {
                source_app: r.get(0)?,
                category: r.get(1)?,
            })
        })
        .map_err(db_err)?
        .collect::<rusqlite::Result<_>>()
        .map_err(db_err)?;
    let definitions = Definitions {
        version: sidecar::VERSION,
        categories: list(Kind::Category)?,
        tags: list(Kind::Tag)?,
        replaced,
        rules,
    };
    let bytes = serde_json::to_vec_pretty(&definitions).map_err(std::io::Error::other)?;
    let path = definitions_path(root);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    sidecar::write_atomic(&path, &bytes)?;
    Ok(())
}

fn read_definitions(root: &Path) -> Result<Option<Definitions>> {
    match std::fs::read(definitions_path(root)) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|e| Error::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, e))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// The uid and name of a label, by id.
fn label_ref(conn: &Connection, kind: Kind, id: i64) -> Result<LabelRef> {
    conn.query_row(
        &format!("SELECT uid, name FROM {} WHERE id = ?1", kind.table()),
        [id],
        |r| {
            Ok(LabelRef {
                id: r.get(0)?,
                name: r.get(1)?,
            })
        },
    )
    .optional()
    .map_err(db_err)?
    .ok_or_else(|| kind.not_found(id))
}

/// Fails if another label of this kind than `except` has `name`.
fn check_free(conn: &Connection, kind: Kind, name: &str, except: Option<i64>) -> Result<()> {
    let other: Option<i64> = conn
        .query_row(
            &format!("SELECT id FROM {} WHERE name = ?1", kind.table()),
            [name],
            |r| r.get(0),
        )
        .optional()
        .map_err(db_err)?;
    match other {
        Some(id) if Some(id) != except => Err(Error::NameTaken {
            kind: kind.noun(),
            name: name.to_owned(),
        }),
        _ => Ok(()),
    }
}

fn insert_label(
    conn: &Connection,
    kind: Kind,
    uid: Option<&str>,
    name: &str,
    color: Option<Rgb>,
) -> Result<i64> {
    let color = if let Some(c) = color {
        c
    } else {
        {
            let n: i64 = conn
                .query_row(&format!("SELECT count(*) FROM {}", kind.table()), [], |r| {
                    r.get(0)
                })
                .map_err(db_err)?;
            PALETTE[usize::try_from(n).unwrap_or_default() % PALETTE.len()]
        }
    };
    conn.execute(
        &format!(
            "INSERT INTO {} (uid, name, color) \
             VALUES (coalesce(?1, lower(hex(randomblob(8)))), ?2, ?3)",
            kind.table()
        ),
        params![uid, name, to_int(color)],
    )
    .map_err(db_err)?;
    Ok(conn.last_insert_rowid())
}

/// The screenshots that have this label.
fn holders(conn: &Connection, kind: Kind, id: i64) -> Result<Vec<i64>> {
    let sql = match kind {
        Kind::Category => "SELECT id FROM screenshots WHERE category_id = ?1",
        Kind::Tag => "SELECT screenshot_id FROM screenshot_tags WHERE tag_id = ?1",
    };
    let mut stmt = conn.prepare_cached(sql).map_err(db_err)?;
    stmt.query_map([id], |r| r.get(0))
        .map_err(db_err)?
        .collect::<rusqlite::Result<_>>()
        .map_err(db_err)
}

/// Remembers that `uid` was merged into `by` or, with `None`, deleted, and
/// points what was merged into `uid` at `by` too, so lookups never chain.
fn replace(conn: &Connection, uid: &str, by: Option<&str>) -> Result<()> {
    conn.execute(
        "UPDATE label_replacements SET replaced_by = ?2 WHERE replaced_by = ?1",
        params![uid, by],
    )
    .map_err(db_err)?;
    conn.execute(
        "INSERT OR REPLACE INTO label_replacements (uid, replaced_by) VALUES (?1, ?2)",
        params![uid, by],
    )
    .map_err(db_err)?;
    Ok(())
}

impl Library {
    /// All categories or all tags, A to Z, with how many screenshots have
    /// each.
    pub fn labels(&self, kind: Kind) -> Result<Vec<Label>> {
        let counted = match kind {
            Kind::Category => "SELECT count(*) FROM screenshots WHERE category_id = l.id",
            Kind::Tag => "SELECT count(*) FROM screenshot_tags WHERE tag_id = l.id",
        };
        let mut stmt = self
            .conn
            .prepare_cached(&format!(
                "SELECT l.id, l.uid, l.name, l.color, ({counted}) FROM {} l \
                 ORDER BY l.name COLLATE NOCASE",
                kind.table()
            ))
            .map_err(db_err)?;
        stmt.query_map([], |r| {
            Ok(Label {
                id: r.get(0)?,
                uid: r.get(1)?,
                name: r.get(2)?,
                color: from_int(r.get(3)?),
                count: count(r.get(4)?),
            })
        })
        .map_err(db_err)?
        .collect::<rusqlite::Result<_>>()
        .map_err(db_err)
    }

    /// How many screenshots have no category.
    pub fn uncategorised_count(&self) -> Result<u64> {
        self.conn
            .query_row(
                "SELECT count(*) FROM screenshots WHERE category_id IS NULL",
                [],
                |r| r.get(0),
            )
            .map(count)
            .map_err(db_err)
    }

    /// Runs `change` and rewrites `labels.json` in one transaction: if the
    /// file can't be written, the index is left as it was.
    fn change_definitions<T>(
        &mut self,
        change: impl FnOnce(&Transaction<'_>) -> Result<T>,
    ) -> Result<T> {
        let tx = self.conn.transaction().map_err(db_err)?;
        let out = change(&tx)?;
        write_definitions(&tx, &self.root)?;
        tx.commit().map_err(db_err)?;
        Ok(out)
    }

    /// Makes a category or tag; without a colour it gets the next one in
    /// [`PALETTE`]. Returns its id.
    pub fn create_label(&mut self, kind: Kind, name: &str, color: Option<Rgb>) -> Result<i64> {
        let name = clean_name(name)?;
        self.change_definitions(|tx| {
            check_free(tx, kind, &name, None)?;
            insert_label(tx, kind, None, &name, color)
        })
    }

    /// Renames a category or tag. Only `labels.json` and the index change;
    /// sidecars name it by its uid.
    pub fn rename_label(&mut self, kind: Kind, id: i64, name: &str) -> Result<()> {
        let name = clean_name(name)?;
        self.change_definitions(|tx| {
            check_free(tx, kind, &name, Some(id))?;
            let changed = tx
                .execute(
                    &format!("UPDATE {} SET name = ?2 WHERE id = ?1", kind.table()),
                    params![id, name],
                )
                .map_err(db_err)?;
            if changed == 0 {
                return Err(kind.not_found(id));
            }
            Ok(())
        })
    }

    /// Gives a category or tag a new colour.
    pub fn recolor_label(&mut self, kind: Kind, id: i64, color: Rgb) -> Result<()> {
        self.change_definitions(|tx| {
            let changed = tx
                .execute(
                    &format!("UPDATE {} SET color = ?2 WHERE id = ?1", kind.table()),
                    params![id, to_int(color)],
                )
                .map_err(db_err)?;
            if changed == 0 {
                return Err(kind.not_found(id));
            }
            Ok(())
        })
    }

    /// Moves everything in category or tag `from` to `into` and removes
    /// `from`; rules for `from` now use `into`.
    pub fn merge_labels(&mut self, kind: Kind, from: i64, into: i64) -> Result<()> {
        if from == into {
            return Ok(());
        }
        let affected = self.change_definitions(|tx| {
            let old = label_ref(tx, kind, from)?;
            let new = label_ref(tx, kind, into)?;
            let affected = holders(tx, kind, from)?;
            match kind {
                Kind::Category => {
                    tx.execute(
                        "UPDATE screenshots SET category_id = ?2 WHERE category_id = ?1",
                        [from, into],
                    )
                    .map_err(db_err)?;
                    tx.execute(
                        "UPDATE category_rules SET category_id = ?2 WHERE category_id = ?1",
                        [from, into],
                    )
                    .map_err(db_err)?;
                }
                Kind::Tag => {
                    tx.execute(
                        "INSERT OR IGNORE INTO screenshot_tags (tag_id, screenshot_id) \
                         SELECT ?2, screenshot_id FROM screenshot_tags WHERE tag_id = ?1",
                        [from, into],
                    )
                    .map_err(db_err)?;
                }
            }
            tx.execute(
                &format!("DELETE FROM {} WHERE id = ?1", kind.table()),
                [from],
            )
            .map_err(db_err)?;
            replace(tx, &old.id, Some(&new.id))?;
            Ok(affected)
        })?;
        self.write_sidecars(&affected)
    }

    /// Deletes a category (its screenshots get none, its rules go) or a
    /// tag (it comes off every screenshot).
    pub fn delete_label(&mut self, kind: Kind, id: i64) -> Result<()> {
        let affected = self.change_definitions(|tx| {
            let old = label_ref(tx, kind, id)?;
            let affected = holders(tx, kind, id)?;
            // ON DELETE SET NULL / CASCADE does the rest.
            tx.execute(&format!("DELETE FROM {} WHERE id = ?1", kind.table()), [id])
                .map_err(db_err)?;
            replace(tx, &old.id, None)?;
            Ok(affected)
        })?;
        self.write_sidecars(&affected)
    }

    /// Puts screenshots in a category, or with `None` in none. Ids that
    /// are not in the library are skipped.
    pub fn set_category(&mut self, ids: &[i64], category: Option<i64>) -> Result<()> {
        let tx = self.conn.transaction().map_err(db_err)?;
        if let Some(c) = category {
            label_ref(&tx, Kind::Category, c)?;
        }
        {
            let mut stmt = tx
                .prepare_cached("UPDATE screenshots SET category_id = ?2 WHERE id = ?1")
                .map_err(db_err)?;
            for id in ids {
                stmt.execute(params![id, category]).map_err(db_err)?;
            }
        }
        tx.commit().map_err(db_err)?;
        self.write_sidecars(ids)
    }

    /// Adds tags to screenshots. Ids that are not in the library are
    /// skipped.
    pub fn add_tags(&mut self, ids: &[i64], tags: &[i64]) -> Result<()> {
        self.change_tags(ids, tags, true)
    }

    /// Takes tags off screenshots.
    pub fn remove_tags(&mut self, ids: &[i64], tags: &[i64]) -> Result<()> {
        self.change_tags(ids, tags, false)
    }

    fn change_tags(&mut self, ids: &[i64], tags: &[i64], add: bool) -> Result<()> {
        let tx = self.conn.transaction().map_err(db_err)?;
        for tag in tags {
            label_ref(&tx, Kind::Tag, *tag)?;
        }
        {
            let mut stmt = tx
                .prepare_cached(if add {
                    "INSERT OR IGNORE INTO screenshot_tags (tag_id, screenshot_id) \
                     SELECT ?1, id FROM screenshots WHERE id = ?2"
                } else {
                    "DELETE FROM screenshot_tags WHERE tag_id = ?1 AND screenshot_id = ?2"
                })
                .map_err(db_err)?;
            for tag in tags {
                for id in ids {
                    stmt.execute([tag, id]).map_err(db_err)?;
                }
            }
        }
        tx.commit().map_err(db_err)?;
        self.write_sidecars(ids)
    }

    /// The tag ids of each of these screenshots; one with no tags is left
    /// out.
    pub fn tags_of(&self, ids: &[i64]) -> Result<HashMap<i64, Vec<i64>>> {
        let mut out: HashMap<i64, Vec<i64>> = HashMap::new();
        for chunk in ids.chunks(CHUNK) {
            let marks = vec!["?"; chunk.len()].join(",");
            let mut stmt = self
                .conn
                .prepare_cached(&format!(
                    "SELECT screenshot_id, tag_id FROM screenshot_tags \
                     WHERE screenshot_id IN ({marks})"
                ))
                .map_err(db_err)?;
            let rows = stmt
                .query_map(rusqlite::params_from_iter(chunk), |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
                })
                .map_err(db_err)?;
            for row in rows {
                let (s, t) = row.map_err(db_err)?;
                out.entry(s).or_default().push(t);
            }
        }
        Ok(out)
    }

    /// The rules, by source app A to Z.
    pub fn rules(&self) -> Result<Vec<Rule>> {
        let mut stmt = self
            .conn
            .prepare_cached(
                "SELECT source_app, category_id FROM category_rules \
                 ORDER BY source_app COLLATE NOCASE",
            )
            .map_err(db_err)?;
        stmt.query_map([], |r| {
            Ok(Rule {
                source_app: r.get(0)?,
                category: r.get(1)?,
            })
        })
        .map_err(db_err)?
        .collect::<rusqlite::Result<_>>()
        .map_err(db_err)
    }

    /// From now on, captures from `source_app` (ignoring case) go into
    /// `category`. Replaces a rule for the same app. Captures already in
    /// the library are not moved.
    pub fn set_rule(&mut self, source_app: &str, category: i64) -> Result<()> {
        let app = source_app.trim();
        if app.is_empty() {
            return Err(Error::EmptyName);
        }
        self.change_definitions(|tx| {
            label_ref(tx, Kind::Category, category)?;
            tx.execute(
                "INSERT OR REPLACE INTO category_rules (source_app, category_id) VALUES (?1, ?2)",
                params![app, category],
            )
            .map_err(db_err)?;
            Ok(())
        })
    }

    /// Removes the rule for `source_app`, if there is one.
    pub fn remove_rule(&mut self, source_app: &str) -> Result<()> {
        self.change_definitions(|tx| {
            tx.execute(
                "DELETE FROM category_rules WHERE source_app = ?1",
                [source_app.trim()],
            )
            .map_err(db_err)?;
            Ok(())
        })
    }

    /// The category a rule puts captures from `source_app` in.
    pub(crate) fn rule_for(&self, source_app: &str) -> Result<Option<i64>> {
        self.conn
            .prepare_cached("SELECT category_id FROM category_rules WHERE source_app = ?1")
            .map_err(db_err)?
            .query_row([source_app.trim()], |r| r.get(0))
            .optional()
            .map_err(db_err)
    }

    /// Every source app in the library, A to Z, for picking one for a rule.
    pub fn source_apps(&self) -> Result<Vec<String>> {
        let mut stmt = self
            .conn
            .prepare_cached(
                "SELECT DISTINCT source_app FROM screenshots \
                 WHERE source_app IS NOT NULL ORDER BY source_app COLLATE NOCASE",
            )
            .map_err(db_err)?;
        let mut apps: Vec<String> = stmt
            .query_map([], |r| r.get(0))
            .map_err(db_err)?
            .collect::<rusqlite::Result<_>>()
            .map_err(db_err)?;
        apps.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
        Ok(apps)
    }

    /// Writes the sidecars of these screenshots from the index. The index
    /// has already changed, so a failure is reported as
    /// [`Error::Sidecar`] after trying them all; the next rescan tries
    /// those again.
    pub(crate) fn write_sidecars(&self, ids: &[i64]) -> Result<()> {
        let mut failed = 0;
        let mut first = None;
        for chunk in ids.chunks(CHUNK) {
            let marks = vec!["?"; chunk.len()].join(",");
            let rows = self.sidecar_rows(chunk, &marks)?;
            let mut tags = self.tag_refs(chunk, &marks)?;
            let mut outdated = Vec::new();
            for (id, path, known) in rows {
                let file = layout::absolute(&self.root, &path);
                let tags = tags.remove(&id).unwrap_or_default();
                if let Err(e) = sidecar::update(&file, |s| {
                    s.capture = known.capture;
                    s.favourite = known.favourite;
                    s.edited_at = known.edited_at;
                    s.annotation_text = known.annotation_text;
                    s.note = known.note;
                    s.category = known.category;
                    s.tags = tags;
                }) {
                    tracing::warn!(error = %e, id, "could not write a sidecar");
                    failed += 1;
                    first.get_or_insert_with(|| e.to_string());
                    outdated.push(id);
                }
            }
            self.conn
                .prepare_cached(&format!(
                    "UPDATE screenshots SET in_sidecar = 1 WHERE in_sidecar = 0 AND id IN ({marks})"
                ))
                .map_err(db_err)?
                .execute(rusqlite::params_from_iter(chunk))
                .map_err(db_err)?;
            for id in outdated {
                self.conn
                    .execute("UPDATE screenshots SET in_sidecar = 0 WHERE id = ?1", [id])
                    .map_err(db_err)?;
            }
        }
        match first {
            None => Ok(()),
            Some(first) => Err(Error::Sidecar { failed, first }),
        }
    }

    /// What the sidecars of these screenshots should say, but for their
    /// tags, with their ids and paths.
    fn sidecar_rows(&self, ids: &[i64], marks: &str) -> Result<Vec<(i64, String, Sidecar)>> {
        let time = |ms: i64| sidecar::format_time(crate::from_millis(ms));
        self.conn
            .prepare_cached(&format!(
                "SELECT s.id, s.path, c.uid, c.name, s.captured_at, s.capture_mode, \
                 s.source_app, s.window_title, s.favourite, s.edited_at, x.annotations, x.note \
                 FROM screenshots s LEFT JOIN categories c ON c.id = s.category_id \
                 LEFT JOIN screenshot_texts x ON x.screenshot_id = s.id WHERE s.id IN ({marks})"
            ))
            .map_err(db_err)?
            .query_map(rusqlite::params_from_iter(ids), |r| {
                let category = match (r.get(2)?, r.get(3)?) {
                    (Some(id), Some(name)) => Some(LabelRef { id, name }),
                    _ => None,
                };
                let known = Sidecar {
                    capture: Some(CaptureInfo {
                        at: time(r.get(4)?),
                        mode: r.get(5)?,
                        source_app: r.get(6)?,
                        window_title: r.get(7)?,
                    }),
                    favourite: r.get(8)?,
                    edited_at: r.get::<_, Option<i64>>(9)?.map(time),
                    annotation_text: r.get(10)?,
                    note: r.get(11)?,
                    category,
                    ..Sidecar::default()
                };
                Ok((r.get(0)?, r.get(1)?, known))
            })
            .map_err(db_err)?
            .collect::<rusqlite::Result<_>>()
            .map_err(db_err)
    }

    /// The tags of these screenshots, as sidecars name them.
    fn tag_refs(&self, ids: &[i64], marks: &str) -> Result<HashMap<i64, Vec<LabelRef>>> {
        let mut tags: HashMap<i64, Vec<LabelRef>> = HashMap::new();
        let mut stmt = self
            .conn
            .prepare_cached(&format!(
                "SELECT st.screenshot_id, t.uid, t.name FROM screenshot_tags st \
                 JOIN tags t ON t.id = st.tag_id WHERE st.screenshot_id IN ({marks}) \
                 ORDER BY t.name COLLATE NOCASE"
            ))
            .map_err(db_err)?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(ids), |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    LabelRef {
                        id: r.get(1)?,
                        name: r.get(2)?,
                    },
                ))
            })
            .map_err(db_err)?;
        for row in rows {
            let (s, t) = row.map_err(db_err)?;
            tags.entry(s).or_default().push(t);
        }
        Ok(tags)
    }

    /// Reads the names, colours, rules and replacements in `labels.json`
    /// into a new index. A file that can't be read is set aside, so that the
    /// library can still be opened; the names in the sidecars are used then.
    pub(crate) fn restore_definitions(&mut self) -> Result<()> {
        let definitions = match read_definitions(&self.root) {
            Ok(Some(d)) => d,
            Ok(None) => return Ok(()),
            Err(Error::Io(e)) if e.kind() == std::io::ErrorKind::InvalidData => {
                let path = definitions_path(&self.root);
                let backup = path.with_extension("json.bak");
                tracing::warn!(error = %e, backup = %backup.display(), "setting labels.json aside");
                std::fs::rename(&path, &backup)?;
                return Ok(());
            }
            Err(e) => return Err(e),
        };
        let tx = self.conn.transaction().map_err(db_err)?;
        define(&tx, &definitions, &mut HashMap::new())?;
        tx.commit().map_err(db_err)
    }

    /// Reads categories, tags and rules back from `labels.json` and every
    /// indexed screenshot's sidecar, after the index was rebuilt from the
    /// files. A sidecar naming a category or tag that was merged
    /// gets the one it was merged into; one that was deleted is ignored.
    /// If `labels.json` is gone too, the names in the sidecars are used.
    pub fn restore_labels(&mut self) -> Result<RestoreReport> {
        let root = self.root.clone();
        let tx = self.conn.transaction().map_err(db_err)?;
        let report = restore_all(&tx, &root)?;
        tx.commit().map_err(db_err)?;
        Ok(report)
    }
}

/// [`Library::restore_labels`], within a transaction.
pub(crate) fn restore_all(tx: &Connection, root: &Path) -> Result<RestoreReport> {
    let definitions = read_definitions(root)?.unwrap_or_default();
    let mut report = RestoreReport::default();
    let mut known = HashMap::new();
    define(tx, &definitions, &mut known)?;
    let ids: Vec<i64> = tx
        .prepare("SELECT id FROM screenshots")
        .map_err(db_err)?
        .query_map([], |r| r.get(0))
        .map_err(db_err)?
        .collect::<rusqlite::Result<_>>()
        .map_err(db_err)?;
    restore_screenshots(tx, root, &ids, &mut known, &mut report)?;
    let n = |kind: Kind| -> Result<usize> {
        tx.query_row(&format!("SELECT count(*) FROM {}", kind.table()), [], |r| {
            r.get::<_, i64>(0)
        })
        .map(|n| usize::try_from(n).unwrap_or_default())
        .map_err(db_err)
    };
    report.categories = n(Kind::Category)?;
    report.tags = n(Kind::Tag)?;
    write_definitions(tx, root)?;
    Ok(report)
}

/// Gives new index entries the category and tags their sidecars name,
/// making those the index doesn't have.
pub(crate) fn restore_some(tx: &Connection, root: &Path, ids: &[i64]) -> Result<()> {
    let mut report = RestoreReport::default();
    restore_screenshots(tx, root, ids, &mut HashMap::new(), &mut report)?;
    if report.screenshots > 0 {
        write_definitions(tx, root)?;
    }
    Ok(())
}

/// Puts everything in `labels.json` into the index.
fn define(tx: &Connection, definitions: &Definitions, known: &mut KnownLabels) -> Result<()> {
    for (kind, list) in [
        (Kind::Category, &definitions.categories),
        (Kind::Tag, &definitions.tags),
    ] {
        for d in list {
            let Ok(name) = clean_name(&d.name) else {
                continue;
            };
            let id = restore_one(tx, kind, &d.id, &name, from_hex(&d.color))?;
            known.insert((kind, d.id.clone()), id);
        }
    }
    for (uid, by) in &definitions.replaced {
        tx.execute(
            "INSERT OR REPLACE INTO label_replacements (uid, replaced_by) VALUES (?1, ?2)",
            params![uid, by],
        )
        .map_err(db_err)?;
    }
    for rule in &definitions.rules {
        if let Some(c) = known.get(&(Kind::Category, rule.category.clone())) {
            tx.execute(
                "INSERT OR REPLACE INTO category_rules (source_app, category_id) VALUES (?1, ?2)",
                params![rule.source_app, c],
            )
            .map_err(db_err)?;
        }
    }
    Ok(())
}

/// Ids of categories and tags by uid.
type KnownLabels = HashMap<(Kind, String), i64>;

/// Gives these screenshots the category and tags their sidecars name.
fn restore_screenshots(
    tx: &Connection,
    root: &Path,
    ids: &[i64],
    known: &mut KnownLabels,
    report: &mut RestoreReport,
) -> Result<()> {
    let mut stmt = tx
        .prepare_cached("SELECT path FROM screenshots WHERE id = ?1")
        .map_err(db_err)?;
    for &id in ids {
        let path: String = stmt.query_row([id], |r| r.get(0)).map_err(db_err)?;
        let sidecar = match sidecar::read(&layout::absolute(root, &path)) {
            Ok(Some(s)) => s,
            Ok(None) => continue,
            Err(e) => {
                tracing::warn!(error = %e, path, "could not read a sidecar");
                report.unreadable += 1;
                continue;
            }
        };
        let mut restored = false;
        if let Some(c) = &sidecar.category
            && let Some(c) = resolve(tx, known, Kind::Category, c)?
        {
            tx.execute(
                "UPDATE screenshots SET category_id = ?2 WHERE id = ?1",
                [id, c],
            )
            .map_err(db_err)?;
            restored = true;
        }
        for t in &sidecar.tags {
            if let Some(t) = resolve(tx, known, Kind::Tag, t)? {
                tx.execute(
                    "INSERT OR IGNORE INTO screenshot_tags (tag_id, screenshot_id) \
                     VALUES (?1, ?2)",
                    [t, id],
                )
                .map_err(db_err)?;
                restored = true;
            }
        }
        report.screenshots += usize::from(restored);
    }
    Ok(())
}

/// The id of the category or tag a sidecar names: the one it was merged
/// into, if it was; `None` if it was deleted. One the index doesn't have
/// is made from the sidecar's name.
fn resolve(
    tx: &Connection,
    known: &mut KnownLabels,
    kind: Kind,
    r: &LabelRef,
) -> Result<Option<i64>> {
    let mut uid = r.id.clone();
    let mut name = Some(r.name.clone());
    for _ in 0..32 {
        let by: Option<Option<String>> = tx
            .query_row(
                "SELECT replaced_by FROM label_replacements WHERE uid = ?1",
                [&uid],
                |row| row.get(0),
            )
            .optional()
            .map_err(db_err)?;
        match by {
            None => break,
            Some(None) => return Ok(None),
            Some(Some(next)) => {
                uid = next;
                // The name in the sidecar was the old one's.
                name = None;
            }
        }
    }
    if let Some(id) = known.get(&(kind, uid.clone())) {
        return Ok(Some(*id));
    }
    let existing: Option<i64> = tx
        .query_row(
            &format!("SELECT id FROM {} WHERE uid = ?1", kind.table()),
            [&uid],
            |row| row.get(0),
        )
        .optional()
        .map_err(db_err)?;
    let id = match (existing, name.as_deref().map(clean_name)) {
        (Some(id), _) => id,
        (None, Some(Ok(name))) => restore_one(tx, kind, &uid, &name, None)?,
        // Merged into one whose name is lost too.
        (None, _) => return Ok(None),
    };
    known.insert((kind, uid), id);
    Ok(Some(id))
}

/// Puts a category or tag from `labels.json` or a sidecar into the index:
/// updates the one with this uid, or adopts one with the same name, or
/// makes it. Returns its id.
fn restore_one(
    conn: &Connection,
    kind: Kind,
    uid: &str,
    name: &str,
    color: Option<Rgb>,
) -> Result<i64> {
    let table = kind.table();
    let by_uid: Option<i64> = conn
        .query_row(
            &format!("SELECT id FROM {table} WHERE uid = ?1"),
            [uid],
            |r| r.get(0),
        )
        .optional()
        .map_err(db_err)?;
    let by_name: Option<i64> = conn
        .query_row(
            &format!("SELECT id FROM {table} WHERE name = ?1"),
            [name],
            |r| r.get(0),
        )
        .optional()
        .map_err(db_err)?;
    match (by_uid, by_name) {
        (Some(id), other) => {
            if other.is_none_or(|o| o == id) {
                conn.execute(
                    &format!("UPDATE {table} SET name = ?2 WHERE id = ?1"),
                    params![id, name],
                )
                .map_err(db_err)?;
            }
            if let Some(c) = color {
                conn.execute(
                    &format!("UPDATE {table} SET color = ?2 WHERE id = ?1"),
                    params![id, to_int(c)],
                )
                .map_err(db_err)?;
            }
            Ok(id)
        }
        (None, Some(id)) => Ok(id),
        (None, None) => insert_label(conn, kind, Some(uid), name, color),
    }
}

#[cfg(test)]
mod tests;
