//! Searching the library: what is typed in the search box, and the
//! full-text index that answers it.
//!
//! A search is words and filters. Words match the start of any word in a
//! screenshot's tags, category, app, window title, file name, annotations
//! or recognised text; `"in quotes"` they match as a phrase, whole. Filters
//! are written `app:chrome`, `tag:"to do"`, `category:work`,
//! `is:favourite`, `is:edited`, `before:2026-11-01` and `after:2026-11`.
//! A screenshot has to match all of it, except that of several apps, or
//! several categories, any one will do, since it can only have one.
//!
//! The index is an FTS5 table that triggers in the database keep up to
//! date (see [`schema`](crate::schema)), so whatever changes a screenshot
//! can't forget to.

use std::ops::Range;

use jiff::civil::Date;
use jiff::tz::TimeZone;
use rusqlite::types::Value;
use rusqlite::{Connection, params};

use crate::{Kind, Library, Result, db_err};

/// How a word is split and compared, the same as in the index's schema:
/// letters and digits, ignoring case and accents.
const TOKENIZER: &str = "unicode61 remove_diacritics 2";

/// How well a screenshot matches, best (lowest) first. The weights are of
/// the index's columns, in order: tags, category, app, window title, file
/// name, annotations, recognised text. What the user wrote on purpose
/// counts most; recognised text is long and full of chance matches.
/// Rounded, so a slightly longer title doesn't outweigh the date.
pub(crate) const RELEVANCE: &str =
    "round(bm25(screenshot_search, 10.0, 8.0, 6.0, 4.0, 2.0, 5.0, 1.0), 1)";

/// A word or phrase to find.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Word {
    pub text: String,
    /// It was in quotes: only whole words match, not their beginnings.
    pub whole: bool,
}

/// One `key:value` filter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SearchFilter {
    App(String),
    Tag(String),
    Category(String),
    Favourite,
    Edited,
    /// Taken before this day began, in local time.
    Before(Date),
    /// Taken on this day or later, in local time.
    After(Date),
}

impl SearchFilter {
    /// The filter as it is typed; [`tokens`] reads it back.
    #[must_use]
    pub fn to_text(&self) -> String {
        match self {
            Self::App(v) => format!("app:{}", quoted(v)),
            Self::Tag(v) => format!("tag:{}", quoted(v)),
            Self::Category(v) => format!("category:{}", quoted(v)),
            Self::Favourite => "is:favourite".to_owned(),
            Self::Edited => "is:edited".to_owned(),
            Self::Before(d) => format!("before:{d}"),
            Self::After(d) => format!("after:{d}"),
        }
    }
}

/// A filter's value, in quotes if it needs them; a quote inside is doubled.
fn quoted(value: &str) -> String {
    if value.contains(|c: char| c.is_whitespace() || c == '"') {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_owned()
    }
}

/// What part of a search is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenKind {
    Word(Word),
    Filter(SearchFilter),
    /// A filter whose value makes no sense (yet), which is left out of the
    /// search; says what it should be.
    Invalid(&'static str),
}

/// Part of a search, and where it is in the text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    pub span: Range<usize>,
    pub kind: TokenKind,
}

/// Splits what was typed into words and filters.
#[must_use]
pub fn tokens(text: &str) -> Vec<Token> {
    let mut found = Vec::new();
    let mut at = 0;
    while let Some(skip) = text[at..].find(|c: char| !c.is_whitespace()) {
        let start = at + skip;
        let key = text[start..]
            .split_once(':')
            .map(|(key, _)| key)
            .filter(|key| FILTER_KEYS.iter().any(|k| k.eq_ignore_ascii_case(key)));
        let value_start = key.map_or(start, |k| start + k.len() + 1);
        let (value, whole, len) = read_value(&text[value_start..]);
        at = value_start + len;
        let kind = match key {
            Some(key) => filter(&key.to_ascii_lowercase(), value.trim()),
            None => TokenKind::Word(Word { text: value, whole }),
        };
        found.push(Token {
            span: start..at,
            kind,
        });
    }
    found
}

const FILTER_KEYS: [&str; 6] = ["app", "tag", "category", "is", "before", "after"];

/// Reads a value up to the next space, or the closing quote if it opens
/// with one. Returns it, whether it was in (closed) quotes, and how much
/// text it took.
fn read_value(text: &str) -> (String, bool, usize) {
    let Some(inner) = text.strip_prefix('"') else {
        let len = text.find(char::is_whitespace).unwrap_or(text.len());
        return (text[..len].to_owned(), false, len);
    };
    let mut value = String::new();
    let mut chars = inner.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if c != '"' {
            value.push(c);
        } else if chars.next_if(|(_, c)| *c == '"').is_some() {
            value.push('"');
        } else {
            return (value, true, i + 2);
        }
    }
    // Still being typed.
    (value, false, text.len())
}

fn filter(key: &str, value: &str) -> TokenKind {
    let named = |make: fn(String) -> SearchFilter, hint| {
        if value.is_empty() {
            TokenKind::Invalid(hint)
        } else {
            TokenKind::Filter(make(value.to_owned()))
        }
    };
    let dated = |make: fn(Date) -> SearchFilter| {
        parse_date(value).map_or(
            TokenKind::Invalid("a date, like 2026-11-01 or 2026-11"),
            |d| TokenKind::Filter(make(d)),
        )
    };
    match key {
        "app" => named(SearchFilter::App, "the name of an app"),
        "tag" => named(SearchFilter::Tag, "the name of a tag"),
        "category" => named(SearchFilter::Category, "the name of a category"),
        "before" => dated(SearchFilter::Before),
        "after" => dated(SearchFilter::After),
        _ => match value.to_ascii_lowercase().as_str() {
            "favourite" | "favorite" => TokenKind::Filter(SearchFilter::Favourite),
            "edited" => TokenKind::Filter(SearchFilter::Edited),
            _ => TokenKind::Invalid("\"favourite\" or \"edited\""),
        },
    }
}

/// `YYYY-MM-DD`, or the first day of `YYYY-MM` or `YYYY`.
fn parse_date(text: &str) -> Option<Date> {
    let mut parts = text.split('-');
    let year = parts.next().filter(|y| y.len() == 4)?.parse().ok()?;
    let mut part = || match parts.next() {
        None => Some(1),
        Some(p) if (1..=2).contains(&p.len()) => p.parse().ok(),
        Some(_) => None,
    };
    let (month, day) = (part()?, part()?);
    if parts.next().is_some() {
        return None;
    }
    Date::new(year, month, day).ok()
}

/// What to look for in the library.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Search {
    pub words: Vec<Word>,
    pub filters: Vec<SearchFilter>,
}

/// Part of a screenshot that can be searched, for [`Search::highlight`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Tag,
    Category,
    App,
    /// Anything only words search: window title, file name.
    Other,
}

impl Search {
    /// Reads what was typed. Nothing is an error: a filter that makes no
    /// sense is left out, as it usually is one still being typed.
    #[must_use]
    pub fn parse(text: &str) -> Self {
        let mut search = Self::default();
        for token in tokens(text) {
            match token.kind {
                TokenKind::Word(w) => search.words.push(w),
                TokenKind::Filter(f) => search.filters.push(f),
                TokenKind::Invalid(_) => {}
            }
        }
        // Punctuation alone isn't in the index, so it can't be found.
        search
            .words
            .retain(|w| w.text.contains(char::is_alphanumeric));
        search
    }

    /// Whether it finds everything.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.words.is_empty() && self.filters.is_empty()
    }

    /// The words as an FTS5 query; `None` without any.
    pub(crate) fn fts_query(&self) -> Option<String> {
        let terms: Vec<_> = self.words.iter().map(|w| term(&w.text, w.whole)).collect();
        (!terms.is_empty()).then(|| terms.join(" AND "))
    }

    /// Where each of these texts matches the search, as byte ranges. Uses
    /// the index's own way of matching, so what it marks is what was found.
    pub fn highlight(&self, texts: &[(Field, &str)]) -> Result<Vec<Vec<Range<usize>>>> {
        let mut found = vec![Vec::new(); texts.len()];
        let queries: Vec<Option<String>> = texts.iter().map(|t| self.marks(t.0)).collect();
        if queries.iter().all(Option::is_none) {
            return Ok(found);
        }
        // A scratch index of just these texts.
        let conn = Connection::open_in_memory().map_err(db_err)?;
        conn.execute_batch(&format!(
            "CREATE VIRTUAL TABLE t USING fts5(text, tokenize = '{TOKENIZER}')"
        ))
        .map_err(db_err)?;
        for (i, (_, text)) in texts.iter().enumerate() {
            conn.execute(
                "INSERT INTO t (rowid, text) VALUES (?1, ?2)",
                // The marks below must not be in the text already.
                params![index(i), text.replace(['\u{1}', '\u{2}'], " ")],
            )
            .map_err(db_err)?;
        }
        let mut stmt = conn
            .prepare(
                "SELECT highlight(t, 0, char(1), char(2)) FROM t WHERE t MATCH ?1 AND rowid = ?2",
            )
            .map_err(db_err)?;
        for (i, query) in queries.iter().enumerate() {
            let Some(query) = query else { continue };
            let mut rows = stmt.query(params![query, index(i)]).map_err(db_err)?;
            if let Some(row) = rows.next().map_err(db_err)? {
                found[i] = marked(&row.get::<_, String>(0).map_err(db_err)?);
            }
        }
        Ok(found)
    }

    /// The FTS5 query for anything this search looks for in `field`.
    fn marks(&self, field: Field) -> Option<String> {
        let words = self.words.iter().map(|w| term(&w.text, w.whole));
        let filters = self.filters.iter().filter_map(|f| match (f, field) {
            (SearchFilter::App(v), Field::App)
            | (SearchFilter::Tag(v), Field::Tag)
            | (SearchFilter::Category(v), Field::Category)
                if v.contains(char::is_alphanumeric) =>
            {
                Some(term(v, false))
            }
            _ => None,
        });
        let terms: Vec<_> = words.chain(filters).collect();
        (!terms.is_empty()).then(|| terms.join(" OR "))
    }

    /// The SQL conditions of the filters, on `screenshots`.
    pub(crate) fn conditions(
        &self,
        library: &Library,
        params: &mut Vec<Value>,
    ) -> Result<Vec<String>> {
        let mut conditions = Vec::new();
        let mut apps = Vec::new();
        let mut categories = Vec::new();
        for f in &self.filters {
            match f {
                SearchFilter::App(v) => apps.push(v),
                SearchFilter::Category(v) => categories.push(v),
                SearchFilter::Tag(v) => conditions.push(format!(
                    "id IN (SELECT screenshot_id FROM screenshot_tags WHERE tag_id IN ({}))",
                    label_ids(library, Kind::Tag, &[v])?
                )),
                SearchFilter::Favourite => conditions.push("favourite = 1".to_owned()),
                SearchFilter::Edited => conditions.push("edited_at IS NOT NULL".to_owned()),
                SearchFilter::Before(d) => {
                    conditions.push(format!("captured_at < {}", midnight(*d)));
                }
                SearchFilter::After(d) => {
                    conditions.push(format!("captured_at >= {}", midnight(*d)));
                }
            }
        }
        if !categories.is_empty() {
            conditions.push(format!(
                "category_id IN ({})",
                label_ids(library, Kind::Category, &categories)?
            ));
        }
        if !apps.is_empty() {
            let known = library.source_apps()?;
            let matching = any_named(&apps, &known, String::as_str);
            let marks = vec!["?"; matching.len()].join(",");
            params.extend(matching.into_iter().map(|a| Value::Text(a.clone())));
            conditions.push(format!("source_app COLLATE NOCASE IN ({marks})"));
        }
        Ok(conditions)
    }
}

fn index(i: usize) -> i64 {
    i64::try_from(i).unwrap_or(i64::MAX)
}

/// A word or phrase for FTS5, matching the start of its last word unless
/// `whole`.
fn term(text: &str, whole: bool) -> String {
    // A NUL would end the query early.
    let text = text.replace('"', "\"\"").replace('\0', " ");
    format!("\"{text}\"{}", if whole { "" } else { " *" })
}

/// The ranges between the marks in `highlight()`'s output, as they are in
/// the text without the marks.
fn marked(text: &str) -> Vec<Range<usize>> {
    let mut ranges = Vec::new();
    let mut start = 0;
    let mut marks = 0;
    for (i, b) in text.bytes().enumerate() {
        match b {
            1 => {
                start = i - marks;
                marks += 1;
            }
            2 => {
                ranges.push(start..i - marks);
                marks += 1;
            }
            _ => {}
        }
    }
    ranges
}

/// When a day begins in local time, in milliseconds since the Unix epoch.
fn midnight(date: Date) -> i64 {
    date.to_zoned_datetime(TimeZone::system()).map_or_else(
        // Only the first and last days there are can be out of range.
        |_| if date.year() > 0 { i64::MAX } else { i64::MIN },
        |z| z.timestamp().as_millisecond(),
    )
}

/// The ids of the categories or tags the values name, for SQL's `IN`.
fn label_ids(library: &Library, kind: Kind, values: &[&String]) -> Result<String> {
    let labels = library.labels(kind)?;
    let ids: Vec<String> = any_named(values, &labels, |l| &l.name)
        .iter()
        .map(|l| l.id.to_string())
        .collect();
    Ok(ids.join(","))
}

/// The items any of `values` names. A value names the item called exactly
/// that (ignoring case) or, if there is none, those with a word starting
/// with it: `app:chrome` finds "Google Chrome".
fn any_named<'a, T>(values: &[&String], items: &'a [T], name: impl Fn(&T) -> &str) -> Vec<&'a T> {
    let names: Vec<String> = items.iter().map(|i| name(i).to_lowercase()).collect();
    let mut wanted = vec![false; items.len()];
    for value in values {
        let value = value.to_lowercase();
        let exact = names.contains(&value);
        for (name, wanted) in names.iter().zip(&mut wanted) {
            *wanted |= if exact {
                *name == value
            } else {
                has_word_start(name, &value)
            };
        }
    }
    items
        .iter()
        .zip(wanted)
        .filter_map(|(item, wanted)| wanted.then_some(item))
        .collect()
}

/// Whether `value` is in `name` at the start of a word.
fn has_word_start(name: &str, value: &str) -> bool {
    name.match_indices(value).any(|(i, _)| {
        !name[..i]
            .chars()
            .next_back()
            .is_some_and(char::is_alphanumeric)
    })
}

impl Library {
    /// Whether an FTS5 query finds over half of the library. Its words are
    /// then so common that BM25 gives them no weight, and [`RELEVANCE`] is
    /// the same for every match.
    pub(crate) fn is_common(&self, fts_query: &str) -> Result<bool> {
        let half = i64::try_from(self.count()? / 2).unwrap_or(i64::MAX);
        let found: i64 = self
            .conn
            .prepare_cached(
                "SELECT count(*) FROM (SELECT 1 FROM screenshot_search \
                 WHERE screenshot_search MATCH ?1 LIMIT ?2)",
            )
            .map_err(db_err)?
            .query_row(params![fts_query, half + 1], |r| r.get(0))
            .map_err(db_err)?;
        Ok(found > half)
    }

    /// Makes the text of a screenshot's annotations searchable, instead of
    /// what was there before; `None` if it has none (any more).
    pub fn set_annotation_text(&self, id: i64, text: Option<&str>) -> Result<()> {
        self.set_text("annotations", id, text)
    }

    /// Makes the text recognised in a screenshot searchable, instead of
    /// what was there before.
    pub fn set_ocr_text(&self, id: i64, text: Option<&str>) -> Result<()> {
        self.set_text("ocr", id, text)
    }

    fn set_text(&self, column: &str, id: i64, text: Option<&str>) -> Result<()> {
        // Fails if there is no such screenshot.
        self.get(id)?;
        self.conn
            .execute(
                &format!(
                    "INSERT INTO screenshot_texts (screenshot_id, {column}) VALUES (?1, ?2) \
                     ON CONFLICT (screenshot_id) DO UPDATE SET {column} = excluded.{column}"
                ),
                params![id, text],
            )
            .map_err(db_err)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
