//! The library in the order and groups the user browses it in.
//!
//! [`Library::order`] asks SQLite for the ids of every screenshot in the
//! view, in order, with where each group starts: one index scan for most
//! orders, and a few bytes per screenshot, so even a large library is
//! reordered at once. The screenshots themselves are read a screenful at a
//! time with [`Library::get_many`].

use rusqlite::types::{Value, ValueRef};

use crate::search::RELEVANCE;
use crate::{
    COLUMNS, GroupBy, Library, Result, Screenshot, Search, SortBy, db_err, screenshot_from_row,
};

/// Which screenshots to show, and in what order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewQuery {
    pub sort: SortBy,
    /// Newest, largest or Z first; this reverses the whole order, ties too.
    pub descending: bool,
    pub group: GroupBy,
    /// Only favourites.
    pub favourites_only: bool,
    /// Only those in a category, or in none.
    pub category: Option<CategoryFilter>,
    /// Only those with this tag.
    pub tag: Option<i64>,
    /// Only those this finds.
    pub search: Search,
    /// When searching for words, best match first, then newest, instead of
    /// by `sort`.
    pub by_relevance: bool,
}

/// Which category a view shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CategoryFilter {
    /// Screenshots with no category.
    Uncategorised,
    /// Screenshots in the category with this id.
    Only(i64),
}

impl Default for ViewQuery {
    fn default() -> Self {
        Self {
            sort: SortBy::Captured,
            descending: true,
            group: GroupBy::None,
            favourites_only: false,
            category: None,
            tag: None,
            search: Search::default(),
            by_relevance: false,
        }
    }
}

/// A run of screenshots in an [`Order`] that share a group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    /// What they share: `YYYY-MM-DD` or `YYYY-MM` in local time, the
    /// category's name or the source app. `None` for screenshots with no
    /// category or source app.
    pub key: Option<String>,
    /// Index of the first one in [`Order::ids`].
    pub start: usize,
    pub len: usize,
}

/// Every screenshot in a view, by id, in order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Order {
    pub ids: Vec<i64>,
    /// The groups, in order, covering all of `ids`; empty when the view is
    /// not grouped.
    pub groups: Vec<Group>,
}

/// The local date of a capture, to the day or the month.
const DAY: &str = "strftime('%Y-%m-%d', captured_at / 1000, 'unixepoch', 'localtime')";
const MONTH: &str = "strftime('%Y-%m', captured_at / 1000, 'unixepoch', 'localtime')";
/// The name of a screenshot's category.
const CATEGORY: &str =
    "(SELECT categories.name FROM categories WHERE categories.id = screenshots.category_id)";

fn direction(descending: bool) -> &'static str {
    if descending { "DESC" } else { "ASC" }
}

/// The `SELECT` for a view: the id and the group key of each screenshot.
/// Its parameters come with it.
fn order_sql(library: &Library, q: &ViewQuery) -> Result<(String, Vec<Value>)> {
    let words = q.search.fts_query();
    let (by_relevance, sort, descending) = match &words {
        // Every match is as good, so they are newest first; not ranking
        // them keeps a search that finds nearly everything fast.
        Some(w) if q.by_relevance && library.is_common(w)? => (false, SortBy::Captured, true),
        Some(_) if q.by_relevance => (true, q.sort, q.descending),
        _ => (false, q.sort, q.descending),
    };
    let sorted_by = |by| !by_relevance && sort == by;
    let dir = direction(descending);
    // Every term of the sort, ties included, goes the same way, so an
    // index on those terms serves both directions.
    let sort = match sort {
        _ if by_relevance => format!("{RELEVANCE}, captured_at DESC, id DESC"),
        SortBy::Captured => format!("captured_at {dir}, id {dir}"),
        SortBy::SourceApp => {
            format!("source_app COLLATE NOCASE {dir}, captured_at {dir}, id {dir}")
        }
        SortBy::Edited => format!("coalesce(edited_at, captured_at) {dir}, id {dir}"),
        SortBy::Name => format!("name COLLATE NOCASE {dir}, id {dir}"),
        SortBy::FileSize => format!("file_size {dir}, id {dir}"),
        SortBy::Category => {
            format!("{CATEGORY} COLLATE NOCASE {dir}, captured_at {dir}, id {dir}")
        }
    };
    // Groups come first in the order, unless the sort already keeps them
    // together. They follow the sort's direction when they are on the same
    // thing, else their natural one: newest first, apps A to Z.
    let (key, group_order) = match q.group {
        GroupBy::None => ("NULL", None),
        GroupBy::Day | GroupBy::Month => {
            let key = if q.group == GroupBy::Day { DAY } else { MONTH };
            let order = (!sorted_by(SortBy::Captured)).then(|| format!("{key} DESC"));
            (key, order)
        }
        GroupBy::SourceApp => (
            "source_app",
            (!sorted_by(SortBy::SourceApp)).then(|| "source_app COLLATE NOCASE ASC".to_owned()),
        ),
        GroupBy::Category => (
            CATEGORY,
            (!sorted_by(SortBy::Category)).then(|| format!("{CATEGORY} COLLATE NOCASE ASC")),
        ),
    };
    let mut params = Vec::new();
    let mut conditions = Vec::new();
    let mut from = "screenshots";
    if let Some(words) = words {
        params.push(Value::Text(words));
        if by_relevance {
            // CROSS JOIN: read the matches, then look each one up.
            from = "screenshot_search CROSS JOIN screenshots ON id = screenshot_search.rowid";
            conditions.push("screenshot_search MATCH ?".to_owned());
        } else {
            conditions.push(
                "id IN (SELECT rowid FROM screenshot_search WHERE screenshot_search MATCH ?)"
                    .to_owned(),
            );
        }
    }
    conditions.extend(q.search.conditions(library, &mut params)?);
    // Ids are numbers, so they can go in the SQL as they are.
    if q.favourites_only {
        conditions.push("favourite = 1".to_owned());
    }
    match q.category {
        Some(CategoryFilter::Uncategorised) => conditions.push("category_id IS NULL".to_owned()),
        Some(CategoryFilter::Only(c)) => conditions.push(format!("category_id = {c}")),
        None => {}
    }
    if let Some(t) = q.tag {
        conditions.push(format!(
            "id IN (SELECT screenshot_id FROM screenshot_tags WHERE tag_id = {t})"
        ));
    }
    let filter = if conditions.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", conditions.join(" AND "))
    };
    let order = match group_order {
        Some(group) => format!("{group}, {sort}"),
        None => sort,
    };
    let sql = format!("SELECT id, {key} FROM {from} {filter} ORDER BY {order}");
    Ok((sql, params))
}

impl Library {
    /// Every screenshot in the view, in order, with its groups.
    pub fn order(&self, query: &ViewQuery) -> Result<Order> {
        let (sql, params) = order_sql(self, query)?;
        let mut stmt = self.conn.prepare_cached(&sql).map_err(db_err)?;
        let mut rows = stmt
            .query(rusqlite::params_from_iter(params))
            .map_err(db_err)?;
        let grouped = query.group != GroupBy::None;
        let mut order = Order::default();
        while let Some(row) = rows.next().map_err(db_err)? {
            let id: i64 = row.get(0).map_err(db_err)?;
            if grouped {
                // Most rows are in the same group as the one before; only
                // a new group allocates its key.
                let key = match row.get_ref(1).map_err(db_err)? {
                    ValueRef::Text(t) => Some(String::from_utf8_lossy(t)),
                    _ => None,
                };
                // Apps and categories are sorted ignoring (ASCII) case, so
                // they are grouped that way too.
                let same = |g: &Group| match (g.key.as_deref(), key.as_deref()) {
                    (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
                    (a, b) => a == b,
                };
                match order.groups.last_mut() {
                    Some(g) if same(g) => g.len += 1,
                    _ => order.groups.push(Group {
                        key: key.map(std::borrow::Cow::into_owned),
                        start: order.ids.len(),
                        len: 1,
                    }),
                }
            }
            order.ids.push(id);
        }
        Ok(order)
    }

    /// The screenshots with these ids, in the same order; ids that are not
    /// in the library are left out.
    pub fn get_many(&self, ids: &[i64]) -> Result<Vec<Screenshot>> {
        // Well under SQLite's limit on parameters.
        const CHUNK: usize = 900;
        let mut found = std::collections::HashMap::with_capacity(ids.len());
        for chunk in ids.chunks(CHUNK) {
            let marks = vec!["?"; chunk.len()].join(",");
            let mut stmt = self
                .conn
                .prepare_cached(&format!(
                    "SELECT {COLUMNS} FROM screenshots WHERE id IN ({marks})"
                ))
                .map_err(db_err)?;
            let rows = stmt
                .query_map(rusqlite::params_from_iter(chunk), screenshot_from_row)
                .map_err(db_err)?;
            for s in rows {
                let s = s.map_err(db_err)?;
                found.insert(s.id, s);
            }
        }
        Ok(ids.iter().filter_map(|id| found.remove(id)).collect())
    }

    /// Marks or unmarks many screenshots as favourites at once; ids that
    /// are not in the library are skipped.
    pub fn set_favourites(&mut self, ids: &[i64], favourite: bool) -> Result<()> {
        let tx = self.conn.transaction().map_err(db_err)?;
        {
            let mut stmt = tx
                .prepare_cached("UPDATE screenshots SET favourite = ?2 WHERE id = ?1")
                .map_err(db_err)?;
            for id in ids {
                stmt.execute(rusqlite::params![id, favourite])
                    .map_err(db_err)?;
            }
        }
        tx.commit().map_err(db_err)?;
        self.write_sidecars(ids)
    }

    /// SQLite's plan for a view's query, for tests and benchmarks.
    #[doc(hidden)]
    pub fn explain_order_query(&self, query: &ViewQuery) -> Result<String> {
        let (sql, params) = order_sql(self, query)?;
        let mut stmt = self
            .conn
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .map_err(db_err)?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(params), |r| {
                r.get::<_, String>(3)
            })
            .map_err(db_err)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(db_err)?;
        Ok(rows.join("\n"))
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime};

    use super::*;
    use crate::{CaptureMode, Record};

    /// Noon UTC on day `day` after 2026-01-01 plus `secs`, so the local
    /// date is the same in every time zone but the farthest ones.
    fn noon(day: u64, secs: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_767_225_600 + 43_200 + day * 86_400 + secs)
    }

    fn rec(path: &str, at: SystemTime, app: Option<&str>, size: u64) -> Record {
        Record {
            path: path.to_owned(),
            captured_at: at,
            width: 10,
            height: 10,
            file_size: size,
            source_app: app.map(str::to_owned),
            window_title: None,
            mode: CaptureMode::Region,
            content_hash: path.to_owned(),
            favourite: false,
            edited_at: None,
            category: None,
            duration: None,
        }
    }

    /// Ids 1–6: two on 2026-01-01, two on 01-02, one on 02-01 and one
    /// on 02-02, from three apps and none.
    fn library() -> (tempfile::TempDir, Library) {
        let dir = tempfile::tempdir().expect("dir");
        let mut lib = Library::open_in_memory(dir.path()).expect("open");
        // Where sidecars go.
        for month in ["2026/01", "2026/02"] {
            std::fs::create_dir_all(dir.path().join(month)).expect("mkdir");
        }
        let mut records = vec![
            rec("2026/01/b.png", noon(0, 0), Some("firefox"), 300),
            rec("2026/01/a.png", noon(0, 60), Some("Code"), 100),
            rec("2026/01/D.png", noon(1, 0), None, 600),
            rec("2026/01/c.png", noon(1, 60), Some("Firefox"), 200),
            rec("2026/02/f.png", noon(31, 0), Some("Code"), 500),
            rec("2026/02/e.png", noon(32, 0), Some("Terminal"), 400),
        ];
        // Edited: 1 last of all, 5 before 6 was taken.
        records[0].edited_at = Some(noon(40, 0));
        records[4].edited_at = Some(noon(31, 600));
        lib.insert_batch(&records).expect("insert");
        (dir, lib)
    }

    fn ids(lib: &Library, sort: SortBy, descending: bool) -> Vec<i64> {
        lib.order(&ViewQuery {
            sort,
            descending,
            ..ViewQuery::default()
        })
        .expect("order")
        .ids
    }

    #[test]
    fn sorts_by_each_key_both_ways() {
        let (_dir, lib) = library();
        assert_eq!(ids(&lib, SortBy::Captured, true), [6, 5, 4, 3, 2, 1]);
        // No app first, then A to Z ignoring case, then by time.
        assert_eq!(ids(&lib, SortBy::SourceApp, false), [3, 2, 5, 1, 4, 6]);
        assert_eq!(ids(&lib, SortBy::Edited, true), [1, 6, 5, 4, 3, 2]);
        assert_eq!(ids(&lib, SortBy::Name, false), [2, 1, 4, 3, 6, 5]);
        assert_eq!(ids(&lib, SortBy::FileSize, true), [3, 5, 6, 1, 4, 2]);
        for sort in SortBy::ALL {
            let mut reversed = ids(&lib, sort, true);
            reversed.reverse();
            assert_eq!(ids(&lib, sort, false), reversed, "{sort:?}");
        }
    }

    fn groups(order: &Order) -> Vec<(Option<&str>, Vec<i64>)> {
        order
            .groups
            .iter()
            .map(|g| {
                (
                    g.key.as_deref(),
                    order.ids[g.start..g.start + g.len].to_vec(),
                )
            })
            .collect()
    }

    #[test]
    fn groups_by_day_and_month() {
        let (_dir, lib) = library();
        let by_day = lib
            .order(&ViewQuery {
                group: GroupBy::Day,
                ..ViewQuery::default()
            })
            .expect("order");
        assert_eq!(
            groups(&by_day),
            [
                (Some("2026-02-02"), vec![6]),
                (Some("2026-02-01"), vec![5]),
                (Some("2026-01-02"), vec![4, 3]),
                (Some("2026-01-01"), vec![2, 1]),
            ]
        );
        // Sorted by size inside months that stay newest first.
        let by_month = lib
            .order(&ViewQuery {
                sort: SortBy::FileSize,
                descending: false,
                group: GroupBy::Month,
                ..ViewQuery::default()
            })
            .expect("order");
        assert_eq!(
            groups(&by_month),
            [
                (Some("2026-02"), vec![6, 5]),
                (Some("2026-01"), vec![2, 4, 1, 3]),
            ]
        );
    }

    #[test]
    fn groups_by_app() {
        let (_dir, lib) = library();
        let order = lib
            .order(&ViewQuery {
                group: GroupBy::SourceApp,
                ..ViewQuery::default()
            })
            .expect("order");
        let keys: Vec<_> = order.groups.iter().map(|g| g.key.as_deref()).collect();
        // "Firefox" and "firefox" are one app, named as its newest says.
        assert_eq!(
            keys,
            [None, Some("Code"), Some("Firefox"), Some("Terminal")]
        );
        assert_eq!(groups(&order)[1], (Some("Code"), vec![5, 2]));
        assert_eq!(groups(&order)[2], (Some("Firefox"), vec![4, 1]));
        assert_eq!(order.ids.len(), 6);
    }

    #[test]
    fn filters_to_favourites() {
        let (_dir, mut lib) = library();
        lib.set_favourites(&[2, 5, 99], true).expect("star");
        let view = ViewQuery {
            favourites_only: true,
            ..ViewQuery::default()
        };
        assert_eq!(lib.order(&view).expect("order").ids, [5, 2]);
        lib.set_favourites(&[5], false).expect("unstar");
        assert_eq!(lib.order(&view).expect("order").ids, [2]);
        assert!(lib.get(2).expect("get").favourite);
    }

    #[test]
    fn get_many_keeps_the_order_asked_for() {
        let (_dir, lib) = library();
        let got: Vec<i64> = lib
            .get_many(&[4, 99, 1, 6])
            .expect("get")
            .iter()
            .map(|s| s.id)
            .collect();
        assert_eq!(got, [4, 1, 6]);
        let many: Vec<i64> = (1..=2000).collect();
        assert_eq!(lib.get_many(&many).expect("get").len(), 6);
    }

    #[test]
    fn plain_sorts_use_an_index() {
        let (_dir, lib) = library();
        // Category names are in another table, so that order is sorted.
        for sort in SortBy::ALL.into_iter().filter(|s| *s != SortBy::Category) {
            for descending in [true, false] {
                let plan = lib
                    .explain_order_query(&ViewQuery {
                        sort,
                        descending,
                        ..ViewQuery::default()
                    })
                    .expect("plan");
                assert!(plan.contains("INDEX"), "{sort:?}: {plan}");
                assert!(!plan.contains("TEMP B-TREE"), "{sort:?}: {plan}");
            }
        }
        // Grouping by day or app along its own sort needs no extra sort.
        for (sort, group) in [
            (SortBy::Captured, GroupBy::Day),
            (SortBy::Captured, GroupBy::Month),
            (SortBy::SourceApp, GroupBy::SourceApp),
        ] {
            let plan = lib
                .explain_order_query(&ViewQuery {
                    sort,
                    group,
                    ..ViewQuery::default()
                })
                .expect("plan");
            assert!(!plan.contains("TEMP B-TREE"), "{sort:?}/{group:?}: {plan}");
        }
    }
}
