use std::time::{Duration, SystemTime};

use super::*;
use crate::{CaptureMode, GroupBy, RecognizedText, RecognizedWord, Record, SortBy, ViewQuery};

fn record(name: &str, day: u64, app: Option<&str>, title: Option<&str>) -> Record {
    Record {
        path: format!("2026/01/{name}"),
        // Noon UTC, so the local day is the same almost everywhere.
        captured_at: SystemTime::UNIX_EPOCH
            + Duration::from_secs(1_767_225_600 + 43_200 + day * 86_400),
        width: 10,
        height: 10,
        file_size: 100,
        source_app: app.map(str::to_owned),
        window_title: title.map(str::to_owned),
        mode: CaptureMode::Region,
        content_hash: name.to_owned(),
        favourite: false,
        edited_at: None,
        category: None,
        duration: None,
    }
}

/// Ids 1–5, a day apart from 2026-01-01.
fn library() -> (tempfile::TempDir, Library) {
    let dir = tempfile::tempdir().expect("dir");
    std::fs::create_dir_all(dir.path().join("2026/01")).expect("folder");
    let mut lib = Library::open(dir.path()).expect("open");
    let mut records = vec![
        record("a.png", 0, Some("Google Chrome"), Some("Café menu")),
        record("b.png", 1, Some("Code"), Some("main.rs - pixelpouch")),
        record("c.png", 2, None, None),
        record("invoice_42.png", 3, Some("Chromium"), Some("Bug report")),
        record("e.png", 4, Some("Code"), Some("chrome bugs")),
    ];
    records[1].edited_at = Some(records[1].captured_at);
    records[3].favourite = true;
    lib.insert_batch(&records).expect("insert");
    (dir, lib)
}

/// Text on one line, with the words 10 pixels apart.
fn recognized(text: &str) -> RecognizedText {
    let word = |(i, text): (u32, &str)| RecognizedWord {
        text: text.to_owned(),
        left: i * 10,
        top: 5,
        width: 9,
        height: 12,
    };
    RecognizedText {
        lines: vec![(0..).zip(text.split(' ')).map(word).collect()],
    }
}

/// What a search finds, newest first.
fn find(lib: &Library, text: &str) -> Vec<i64> {
    lib.order(&ViewQuery {
        search: Search::parse(text),
        ..ViewQuery::default()
    })
    .expect("search")
    .ids
}

fn date(text: &str) -> Date {
    text.parse().expect("date")
}

#[test]
fn typed_text_becomes_words_and_filters() {
    use SearchFilter as F;
    let search = Search::parse(
        "hello app:chrome TAG:\"to do\" \"two words\" is:favorite before:2026-11-01 after:2026-02",
    );
    let word = |text: &str, whole| Word {
        text: text.to_owned(),
        whole,
    };
    assert_eq!(
        search.words,
        [word("hello", false), word("two words", true)]
    );
    assert_eq!(
        search.filters,
        [
            F::App("chrome".into()),
            F::Tag("to do".into()),
            F::Favourite,
            F::Before(date("2026-11-01")),
            F::After(date("2026-02-01")),
        ]
    );
    // Something else with a colon is just text.
    assert_eq!(Search::parse("https://x.org").words.len(), 1);
    assert!(Search::parse("  - … ").is_empty());
}

#[test]
fn spans_cover_each_part() {
    let text = "é  tag:\"to do\" x";
    let parts: Vec<&str> = tokens(text).iter().map(|t| &text[t.span.clone()]).collect();
    assert_eq!(parts, ["é", "tag:\"to do\"", "x"]);
}

#[test]
fn unfinished_filters_are_left_out() {
    for text in [
        "app:",
        "tag:\"",
        "is:fav",
        "before:2026-1x",
        "after:20",
        "after:2026-13",
        "before:2026-01-02-03",
        "before:2026-",
    ] {
        let found = tokens(text);
        assert!(
            matches!(found[..], [Token { ref span, kind: TokenKind::Invalid(_) }] if *span == (0..text.len())),
            "{text}: {found:?}"
        );
        assert!(Search::parse(text).is_empty());
    }
}

#[test]
fn filters_read_back_as_written() {
    use SearchFilter as F;
    for filter in [
        F::App("Google Chrome".into()),
        F::Tag("6\" screen".into()),
        F::Tag("\"".into()),
        F::Category("Work".into()),
        F::Favourite,
        F::Edited,
        F::Before(date("2026-11-01")),
        F::After(date("2026-01-31")),
    ] {
        let text = format!("x {} y", filter.to_text());
        assert_eq!(Search::parse(&text).filters, [filter], "{text}");
    }
}

#[test]
fn words_match_beginnings_in_any_field() {
    let (_dir, lib) = library();
    assert_eq!(find(&lib, "chrom"), [5, 4, 1]);
    assert_eq!(find(&lib, "CHROME"), [5, 1]);
    assert_eq!(find(&lib, "cafe"), [1], "accents don't matter");
    assert_eq!(find(&lib, "invoice_4"), [4]);
    assert_eq!(find(&lib, "rome"), [0_i64; 0], "not in the middle");
    assert_eq!(find(&lib, "chrome bug"), [5], "every word");
    assert_eq!(find(&lib, "\"bug\""), [4], "whole words in quotes");
    assert_eq!(find(&lib, "\"bug report\""), [4]);
    assert_eq!(find(&lib, "\"report bug\""), [0_i64; 0]);
    assert_eq!(find(&lib, ""), [5, 4, 3, 2, 1]);
}

#[test]
fn odd_input_is_never_an_error() {
    let (_dir, lib) = library();
    for text in [
        "\"",
        "\"\"",
        "a\"b",
        "*",
        "AND",
        "NOT x",
        "(",
        "title:x",
        "^a",
        "a* OR b",
        "😀",
        "x😀",
        "a\0b",
        "app:\"",
        "app:😀",
        "'; DROP",
        "-",
        "before:0001",
        "after:9999-12-31",
        "٣ª",
    ] {
        for by_relevance in [true, false] {
            let query = ViewQuery {
                search: Search::parse(text),
                by_relevance,
                ..ViewQuery::default()
            };
            lib.order(&query)
                .unwrap_or_else(|e| panic!("{text:?}: {e}"));
        }
        Search::parse(text)
            .highlight(&[(Field::App, "a b"), (Field::Other, "")])
            .unwrap_or_else(|e| panic!("{text:?}: {e}"));
    }
}

#[test]
fn filters_combine_with_words() {
    let (_dir, mut lib) = library();
    let bug = lib.create_label(Kind::Tag, "bug", None).expect("tag");
    let bugfix = lib.create_label(Kind::Tag, "bugfix", None).expect("tag");
    let work = lib
        .create_label(Kind::Category, "Work", None)
        .expect("category");
    lib.add_tags(&[1, 2], &[bug]).expect("tag");
    lib.add_tags(&[2, 3], &[bugfix]).expect("tag");
    lib.set_category(&[2, 4], Some(work)).expect("categorise");

    assert_eq!(find(&lib, "app:chrome"), [1], "a word of the app's name");
    assert_eq!(find(&lib, "app:chrom"), [4, 1]);
    assert_eq!(find(&lib, "app:chrome app:code"), [5, 2, 1], "any app");
    assert_eq!(find(&lib, "app:code chrome"), [5]);
    assert_eq!(find(&lib, "tag:bu"), [3, 2, 1]);
    assert_eq!(find(&lib, "tag:BUG"), [2, 1], "the tag called that");
    assert_eq!(find(&lib, "tag:bug tag:bugfix"), [2], "both tags");
    assert_eq!(find(&lib, "tag:nope"), [0_i64; 0]);
    assert_eq!(find(&lib, "category:work"), [4, 2]);
    assert_eq!(find(&lib, "category:work tag:bug main"), [2]);
    assert_eq!(find(&lib, "is:favourite"), [4]);
    assert_eq!(find(&lib, "is:edited"), [2]);
    assert_eq!(find(&lib, "before:2026-01-03"), [2, 1]);
    assert_eq!(find(&lib, "after:2026-01-03"), [5, 4, 3], "that day too");
    assert_eq!(
        find(&lib, "after:2026-01-02 before:2026-01-05 bug"),
        [4, 3, 2]
    );
}

#[test]
fn best_matches_come_first() {
    let (_dir, mut lib) = library();
    let more: Vec<Record> = (0..5)
        .map(|i| record(&format!("more{i}.png"), 30 + i, None, Some("Notes")))
        .collect();
    lib.insert_batch(&more).expect("insert");
    let tag = lib.create_label(Kind::Tag, "Invoice", None).expect("tag");
    lib.add_tags(&[1, 2], &[tag]).expect("tag");
    let mut query = ViewQuery {
        search: Search::parse("invoice"),
        by_relevance: true,
        ..ViewQuery::default()
    };
    // Tagged beats a file name; equals are newest first.
    assert_eq!(lib.order(&query).expect("order").ids, [2, 1, 4]);
    // The direction is the sort's, not relevance's.
    query.descending = false;
    assert_eq!(lib.order(&query).expect("order").ids, [2, 1, 4]);
    // Groups keep their own order, best match first in each.
    query.group = GroupBy::Month;
    let order = lib.order(&query).expect("order");
    assert_eq!(order.ids, [2, 1, 4]);
    assert_eq!(order.groups.len(), 1);
    // Without words there is nothing to rank by.
    query.search = Search::parse("app:c");
    query.sort = SortBy::Captured;
    query.group = GroupBy::None;
    assert_eq!(lib.order(&query).expect("order").ids, [1, 2, 4, 5]);
}

#[test]
fn words_found_nearly_everywhere_are_newest_first() {
    let (_dir, mut lib) = library();
    let tag = lib.create_label(Kind::Tag, "png", None).expect("tag");
    lib.add_tags(&[1], &[tag]).expect("tag");
    let ranks: Vec<f64> = lib
        .conn
        .prepare(&format!(
            "SELECT {RELEVANCE} FROM screenshot_search WHERE screenshot_search MATCH 'png'"
        ))
        .expect("prepare")
        .query_map([], |r| r.get(0))
        .expect("query")
        .collect::<rusqlite::Result<_>>()
        .expect("ranks");
    assert!(ranks.iter().all(|r| r.abs() < 1e-9), "all equal: {ranks:?}");
    // So the shortcut that skips ranking gives the same order.
    let query = ViewQuery {
        search: Search::parse("png"),
        by_relevance: true,
        sort: SortBy::FileSize,
        descending: false,
        ..ViewQuery::default()
    };
    assert_eq!(lib.order(&query).expect("order").ids, [5, 4, 3, 2, 1]);
}

/// Every row the index should hold, checked by building it again.
fn assert_in_sync(lib: &Library) {
    // Which rows each indexed word is in, and where.
    let vocabulary = |table: &str| -> Vec<(String, i64, String, i64)> {
        lib.conn
            .execute_batch(&format!(
                "CREATE VIRTUAL TABLE temp.v USING fts5vocab(main, {table}, instance)"
            ))
            .expect("vocabulary");
        let rows = lib
            .conn
            .prepare("SELECT term, doc, col, offset FROM temp.v ORDER BY 1, 2, 3, 4")
            .expect("prepare")
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .expect("query")
            .collect::<rusqlite::Result<_>>()
            .expect("rows");
        lib.conn.execute_batch("DROP TABLE temp.v").expect("drop");
        rows
    };
    lib.conn
        .execute_batch(
            "CREATE VIRTUAL TABLE fresh USING fts5(
                 tag_names, category_name, app, title, file_name, annotation_text, ocr_text,
                 tokenize = 'unicode61 remove_diacritics 2');
             INSERT INTO fresh (rowid, tag_names, category_name, app, title, file_name,
                                annotation_text, ocr_text) SELECT * FROM search_rows;",
        )
        .expect("build");
    let (indexed, fresh) = (vocabulary("screenshot_search"), vocabulary("fresh"));
    lib.conn.execute_batch("DROP TABLE fresh").expect("drop");
    assert_eq!(indexed, fresh);
}

#[test]
fn index_follows_every_change() {
    let (_dir, mut lib) = library();
    assert_in_sync(&lib);
    let none = [0_i64; 0];

    let red = lib.create_label(Kind::Tag, "red", None).expect("tag");
    let blue = lib.create_label(Kind::Tag, "blue", None).expect("tag");
    lib.add_tags(&[1, 2, 3], &[red]).expect("tag");
    // Again: this one is an INSERT OR IGNORE that is ignored.
    lib.add_tags(&[1, 2], &[red, blue]).expect("tag");
    assert_eq!(find(&lib, "red"), [3, 2, 1]);
    assert_eq!(find(&lib, "red blue"), [2, 1]);
    assert_in_sync(&lib);
    lib.remove_tags(&[1], &[red]).expect("untag");
    assert_eq!(find(&lib, "red"), [3, 2]);
    lib.rename_label(Kind::Tag, red, "crimson").expect("rename");
    assert_eq!(find(&lib, "red"), none);
    assert_eq!(find(&lib, "crimson"), [3, 2]);
    assert_in_sync(&lib);
    lib.merge_labels(Kind::Tag, red, blue).expect("merge");
    assert_eq!(find(&lib, "crimson"), none);
    assert_eq!(find(&lib, "blue"), [3, 2, 1]);
    lib.delete_label(Kind::Tag, blue).expect("delete");
    assert_eq!(find(&lib, "blue"), none);
    assert_in_sync(&lib);

    let work = lib
        .create_label(Kind::Category, "Work", None)
        .expect("category");
    let home = lib
        .create_label(Kind::Category, "Home", None)
        .expect("category");
    lib.set_category(&[1, 2], Some(work)).expect("categorise");
    lib.rename_label(Kind::Category, work, "Office")
        .expect("rename");
    assert_eq!(find(&lib, "work"), none);
    assert_eq!(find(&lib, "office"), [2, 1]);
    lib.merge_labels(Kind::Category, work, home).expect("merge");
    assert_eq!(find(&lib, "home"), [2, 1]);
    assert_in_sync(&lib);
    lib.delete_label(Kind::Category, home).expect("delete");
    assert_eq!(find(&lib, "home"), none);
    assert_in_sync(&lib);

    lib.set_annotation_text(3, Some("look here")).expect("text");
    lib.set_recognized_text(3, &recognized("total 99"))
        .expect("text");
    assert_eq!(find(&lib, "look total"), [3]);
    lib.set_annotation_text(3, Some("no, there")).expect("text");
    assert_eq!(find(&lib, "look"), none);
    assert_eq!(find(&lib, "there total"), [3]);
    lib.set_annotation_text(3, None).expect("text");
    assert_eq!(find(&lib, "there"), none);
    assert!(lib.set_recognized_text(99, &recognized("x")).is_err());
    assert_in_sync(&lib);

    let tag = lib.create_label(Kind::Tag, "last", None).expect("tag");
    lib.add_tags(&[3, 4], &[tag]).expect("tag");
    lib.delete(3).expect("delete");
    assert_eq!(find(&lib, "last"), [4]);
    assert_eq!(find(&lib, "total"), none);
    assert_in_sync(&lib);
}

#[test]
fn highlights_what_matched() {
    let marks = |search: &str, field, text: &'static str| -> Vec<&str> {
        let found = Search::parse(search)
            .highlight(&[(Field::Other, "something else"), (field, text)])
            .expect("highlight");
        found[1].iter().map(|r| &text[r.clone()]).collect()
    };
    assert_eq!(
        marks("caf men", Field::Other, "Le Café menu, café"),
        ["Café", "menu", "café"],
        "whole words"
    );
    // Any word that is there, even if others aren't.
    assert_eq!(
        marks("chrome nope", Field::App, "Google Chrome"),
        ["Chrome"]
    );
    assert_eq!(marks("app:chrome", Field::App, "Google Chrome"), ["Chrome"]);
    assert!(marks("app:chrome", Field::Other, "Google Chrome").is_empty());
    assert_eq!(marks("tag:bug", Field::Tag, "bug"), ["bug"]);
    assert!(marks("", Field::App, "Google Chrome").is_empty());
}

#[test]
fn recognised_text_is_kept_with_its_places() {
    let (_dir, mut lib) = library();
    assert_eq!(
        lib.without_recognized_text().expect("pending"),
        [5, 4, 3, 2, 1]
    );
    let invoice = recognized("Invoice 4127");
    lib.set_recognized_text(4, &invoice).expect("store");
    lib.set_recognized_text(2, &RecognizedText::default())
        .expect("store");
    assert_eq!(lib.without_recognized_text().expect("pending"), [5, 3, 1]);
    assert_eq!(lib.recognized_text(4).expect("read"), Some(invoice));
    assert_eq!(
        lib.recognized_text(2).expect("read"),
        Some(RecognizedText::default()),
        "read, and without text"
    );
    assert_eq!(lib.recognized_text(3).expect("read"), None);

    let search = Search::parse("invoice 41 is:edited");
    assert!(lib.has_words_of(4, &search).expect("match"));
    assert!(!lib.has_words_of(2, &search).expect("match"));
    assert!(!lib.has_words_of(4, &Search::default()).expect("match"));

    lib.set_recognized_text(4, &recognized("Receipt"))
        .expect("store");
    assert!(find(&lib, "4127").is_empty(), "replaced");
    assert_eq!(find(&lib, "receipt"), [4]);
    assert_in_sync(&lib);

    lib.delete(4).expect("delete");
    assert_eq!(lib.recognized_text(4).expect("read"), None);
    assert!(find(&lib, "receipt").is_empty());
}
