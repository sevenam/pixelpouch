use std::time::{Duration, SystemTime};

use image::{Rgba, RgbaImage};
use pixelpouch_core::settings::ImageFormat;

use super::*;
use crate::sidecar::Sidecar;
use crate::{CaptureMode, CategoryFilter, GroupBy, NewCapture, Record, SortBy, ViewQuery};

fn record(name: &str, secs: u64, app: Option<&str>) -> Record {
    Record {
        path: name.to_owned(),
        captured_at: SystemTime::UNIX_EPOCH + Duration::from_secs(1_767_268_800 + secs),
        width: 10,
        height: 10,
        file_size: 100,
        source_app: app.map(str::to_owned),
        window_title: None,
        mode: CaptureMode::Region,
        content_hash: name.to_owned(),
        favourite: false,
        edited_at: None,
        category: None,
        duration: None,
    }
}

fn records() -> Vec<Record> {
    vec![
        record("a.png", 0, Some("Firefox")),
        record("b.png", 1, Some("Code")),
        record("c.png", 2, None),
        record("d.png", 3, Some("firefox")),
    ]
}

/// A library on disk with screenshots 1–4 (their files aren't there, but
/// their folder is, so sidecars can be written).
fn library() -> (tempfile::TempDir, Library) {
    let dir = tempfile::tempdir().expect("dir");
    let mut lib = Library::open(dir.path()).expect("open");
    lib.insert_batch(&records()).expect("insert");
    (dir, lib)
}

fn sidecar(lib: &Library, name: &str) -> Option<Sidecar> {
    sidecar::read(&lib.root().join(name)).expect("read sidecar")
}

fn names(labels: &[Label]) -> Vec<(&str, u64)> {
    labels.iter().map(|l| (l.name.as_str(), l.count)).collect()
}

fn order(lib: &Library, query: &ViewQuery) -> Vec<i64> {
    lib.order(query).expect("order").ids
}

#[test]
fn labels_are_made_renamed_and_recoloured() {
    let (_dir, mut lib) = library();
    let web = lib
        .create_label(Kind::Category, "  Web   pages ", None)
        .expect("create");
    let code = lib
        .create_label(Kind::Category, "Code", Some([1, 2, 3]))
        .expect("create");
    let labels = lib.labels(Kind::Category).expect("labels");
    assert_eq!(names(&labels), [("Code", 0), ("Web pages", 0)]);
    assert_eq!(labels[0].color, [1, 2, 3]);
    assert_eq!(labels[1].color, PALETTE[0]);
    assert!(matches!(
        lib.create_label(Kind::Category, "code", None),
        Err(Error::NameTaken { .. })
    ));
    assert!(matches!(
        lib.create_label(Kind::Tag, " ", None),
        Err(Error::EmptyName)
    ));
    // Tags and categories have names of their own.
    lib.create_label(Kind::Tag, "code", None).expect("tag");

    assert!(matches!(
        lib.rename_label(Kind::Category, web, "CODE"),
        Err(Error::NameTaken { .. })
    ));
    lib.rename_label(Kind::Category, code, "code")
        .expect("only case");
    lib.rename_label(Kind::Category, web, "Web")
        .expect("rename");
    lib.recolor_label(Kind::Category, web, [9, 9, 9])
        .expect("recolour");
    let labels = lib.labels(Kind::Category).expect("labels");
    assert_eq!(names(&labels), [("code", 0), ("Web", 0)]);
    assert_eq!(labels[1].color, [9, 9, 9]);
    assert!(matches!(
        lib.rename_label(Kind::Category, 99, "x"),
        Err(Error::LabelNotFound { id: 99, .. })
    ));
}

#[test]
fn categories_are_assigned_counted_and_kept_in_sidecars() {
    let (_dir, mut lib) = library();
    let web = lib.create_label(Kind::Category, "Web", None).expect("web");
    lib.set_category(&[1, 4, 99], Some(web)).expect("assign");
    assert_eq!(lib.get(1).expect("get").category, Some(web));
    assert_eq!(
        names(&lib.labels(Kind::Category).expect("labels")),
        [("Web", 2)]
    );
    assert_eq!(lib.uncategorised_count().expect("count"), 2);
    let uid = lib.labels(Kind::Category).expect("labels")[0].uid.clone();
    let sc = sidecar(&lib, "a.png").expect("sidecar");
    assert_eq!(sc.category.expect("category").id, uid);
    assert_eq!(sc.version, sidecar::VERSION);
    assert!(sidecar(&lib, "b.png").is_none());

    lib.set_category(&[1], None).expect("clear");
    assert_eq!(sidecar(&lib, "a.png").expect("sidecar").category, None);
    assert!(lib.set_category(&[1], Some(99)).is_err());
}

#[test]
fn tags_are_added_and_removed_in_bulk() {
    let (_dir, mut lib) = library();
    let bug = lib.create_label(Kind::Tag, "bug", None).expect("bug");
    let ui = lib.create_label(Kind::Tag, "ui", None).expect("ui");
    lib.add_tags(&[1, 2, 3, 99], &[bug, ui]).expect("add");
    lib.add_tags(&[1], &[bug]).expect("twice is fine");
    lib.remove_tags(&[2], &[ui]).expect("remove");
    let tags = lib.tags_of(&[1, 2, 3, 4]).expect("tags");
    let mut one = tags[&1].clone();
    one.sort_unstable();
    assert_eq!(one, [bug, ui]);
    assert_eq!(tags[&2], [bug]);
    assert!(!tags.contains_key(&4));
    assert_eq!(
        names(&lib.labels(Kind::Tag).expect("tags")),
        [("bug", 3), ("ui", 2)]
    );
    let sc = sidecar(&lib, "a.png").expect("sidecar");
    assert_eq!(
        sc.tags.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(),
        ["bug", "ui"]
    );
    assert!(lib.add_tags(&[1], &[99]).is_err());
}

#[test]
fn merging_moves_everything_and_rules() {
    let (_dir, mut lib) = library();
    let web = lib.create_label(Kind::Category, "Web", None).expect("web");
    let www = lib.create_label(Kind::Category, "WWW", None).expect("www");
    lib.set_category(&[1], Some(web)).expect("assign");
    lib.set_category(&[2, 4], Some(www)).expect("assign");
    lib.set_rule("Firefox", www).expect("rule");
    let web_uid = lib.labels(Kind::Category).expect("labels")[0].uid.clone();
    lib.merge_labels(Kind::Category, www, web).expect("merge");
    assert_eq!(
        names(&lib.labels(Kind::Category).expect("labels")),
        [("Web", 3)]
    );
    assert_eq!(
        lib.rules().expect("rules"),
        [Rule {
            source_app: "Firefox".to_owned(),
            category: web
        }]
    );
    assert_eq!(
        sidecar(&lib, "b.png")
            .expect("sidecar")
            .category
            .expect("c")
            .id,
        web_uid
    );

    let bug = lib.create_label(Kind::Tag, "bug", None).expect("bug");
    let bugs = lib.create_label(Kind::Tag, "bugs", None).expect("bugs");
    lib.add_tags(&[1, 2], &[bug]).expect("tag");
    lib.add_tags(&[2, 3], &[bugs]).expect("tag");
    lib.merge_labels(Kind::Tag, bugs, bug).expect("merge");
    assert_eq!(names(&lib.labels(Kind::Tag).expect("tags")), [("bug", 3)]);
    assert_eq!(lib.tags_of(&[2]).expect("tags")[&2], [bug]);
}

#[test]
fn deleting_a_category_or_tag_takes_it_off_everything() {
    let (_dir, mut lib) = library();
    let web = lib.create_label(Kind::Category, "Web", None).expect("web");
    let bug = lib.create_label(Kind::Tag, "bug", None).expect("bug");
    lib.set_category(&[1, 2], Some(web)).expect("assign");
    lib.add_tags(&[1, 3], &[bug]).expect("tag");
    lib.set_rule("Code", web).expect("rule");
    lib.delete_label(Kind::Category, web).expect("delete");
    lib.delete_label(Kind::Tag, bug).expect("delete");
    assert!(lib.labels(Kind::Category).expect("labels").is_empty());
    assert!(lib.rules().expect("rules").is_empty());
    assert_eq!(lib.get(1).expect("get").category, None);
    assert!(lib.tags_of(&[1, 3]).expect("tags").is_empty());
    let sc = sidecar(&lib, "a.png").expect("sidecar");
    assert!(sc.category.is_none() && sc.tags.is_empty());
}

#[test]
fn a_failed_labels_file_leaves_the_index_unchanged() {
    let (dir, mut lib) = library();
    let web = lib.create_label(Kind::Category, "Web", None).expect("web");
    lib.set_category(&[1], Some(web)).expect("assign");
    // A folder where the file should go can't be replaced by it.
    let file = dir.path().join(INDEX_DIR).join(DEFINITIONS_FILE);
    std::fs::remove_file(&file).expect("rm");
    std::fs::create_dir(&file).expect("block");
    std::fs::write(file.join("x"), "x").expect("fill");
    assert!(lib.rename_label(Kind::Category, web, "Other").is_err());
    assert!(lib.delete_label(Kind::Category, web).is_err());
    let labels = lib.labels(Kind::Category).expect("labels");
    assert_eq!(names(&labels), [("Web", 1)]);
}

fn capture(app: &str) -> NewCapture {
    NewCapture {
        image: RgbaImage::from_pixel(4, 4, Rgba([1, 2, 3, 255])),
        captured_at: SystemTime::UNIX_EPOCH + Duration::from_secs(1_790_000_000),
        mode: CaptureMode::Window,
        source_app: Some(app.to_owned()),
        window_title: None,
    }
}

#[test]
fn rules_categorise_new_captures() {
    let (_dir, mut lib) = library();
    let web = lib.create_label(Kind::Category, "Web", None).expect("web");
    lib.set_rule(" firefox ", web).expect("rule");
    let saved = lib
        .save(&capture("Firefox"), ImageFormat::Png)
        .expect("save");
    assert_eq!(saved.category, Some(web));
    assert_eq!(lib.get(saved.id).expect("get").category, Some(web));
    let file = lib.file_path(&saved);
    assert!(sidecar::read(&file).expect("read").is_some());
    let other = lib.save(&capture("Code"), ImageFormat::Png).expect("save");
    assert_eq!(other.category, None);
    // Rules don't move what is already in the library.
    assert_eq!(lib.get(1).expect("get").category, None);
    assert_eq!(lib.source_apps().expect("apps"), ["Code", "Firefox"]);

    lib.remove_rule("FIREFOX").expect("remove");
    assert!(lib.rules().expect("rules").is_empty());
    // Deleting a screenshot takes its sidecar too.
    lib.delete(saved.id).expect("delete");
    assert!(!sidecar::path_for(&file).exists());
}

/// Throws the index away and indexes the same files again.
fn rebuild(dir: &tempfile::TempDir, lib: Library) -> Library {
    drop(lib);
    for f in ["index.sqlite", "index.sqlite-wal", "index.sqlite-shm"] {
        let _ = std::fs::remove_file(dir.path().join(INDEX_DIR).join(f));
    }
    let mut lib = Library::open(dir.path()).expect("reopen");
    // In a different order, so the ids differ.
    let mut records = records();
    records.reverse();
    lib.insert_batch(&records).expect("reindex");
    lib
}

fn by_path(lib: &Library) -> Vec<(String, Option<String>, Vec<String>)> {
    let ids = order(lib, &ViewQuery::default());
    let labels = lib.labels(Kind::Category).expect("labels");
    let tag_names = lib.labels(Kind::Tag).expect("tags");
    let tags = lib.tags_of(&ids).expect("tags");
    let mut out: Vec<_> = lib
        .get_many(&ids)
        .expect("get")
        .into_iter()
        .map(|s| {
            let category = s
                .category
                .and_then(|c| labels.iter().find(|l| l.id == c))
                .map(|l| l.name.clone());
            let mut t: Vec<String> = tags
                .get(&s.id)
                .into_iter()
                .flatten()
                .filter_map(|t| tag_names.iter().find(|l| l.id == *t))
                .map(|l| l.name.clone())
                .collect();
            t.sort();
            (s.path.clone(), category, t)
        })
        .collect();
    out.sort();
    out
}

#[test]
fn labels_survive_an_index_rebuild() {
    let (dir, mut lib) = library();
    let web = lib.create_label(Kind::Category, "Web", None).expect("web");
    let work = lib
        .create_label(Kind::Category, "Work", Some([5, 6, 7]))
        .expect("work");
    lib.create_label(Kind::Category, "Empty", None)
        .expect("empty");
    let bug = lib.create_label(Kind::Tag, "bug", None).expect("bug");
    let bugs = lib.create_label(Kind::Tag, "bugs", None).expect("bugs");
    let old = lib.create_label(Kind::Tag, "old", None).expect("old");
    lib.set_category(&[1, 4], Some(web)).expect("assign");
    lib.set_category(&[2], Some(work)).expect("assign");
    lib.add_tags(&[1], &[bug]).expect("tag");
    lib.add_tags(&[2, 3], &[bugs, old]).expect("tag");
    lib.set_rule("Firefox", web).expect("rule");
    // Changes after the sidecars were written: only labels.json knows.
    lib.rename_label(Kind::Category, web, "Browsing")
        .expect("rename");
    lib.merge_labels(Kind::Tag, bugs, bug).expect("merge");
    lib.delete_label(Kind::Tag, old).expect("delete");
    let before = by_path(&lib);
    let categories = lib.labels(Kind::Category).expect("labels");

    let mut lib = rebuild(&dir, lib);
    assert!(
        by_path(&lib)
            .iter()
            .all(|(_, c, t)| c.is_none() && t.is_empty())
    );
    let report = lib.restore_labels().expect("restore");
    assert_eq!(
        report,
        RestoreReport {
            categories: 3,
            tags: 1,
            screenshots: 4,
            unreadable: 0
        }
    );
    assert_eq!(by_path(&lib), before);
    let after = lib.labels(Kind::Category).expect("labels");
    let strip = |l: &[Label]| {
        l.iter()
            .map(|l| (l.uid.clone(), l.name.clone(), l.color, l.count))
            .collect::<Vec<_>>()
    };
    assert_eq!(strip(&after), strip(&categories));
    let rules = lib.rules().expect("rules");
    assert_eq!(rules.len(), 1);
    assert_eq!(rules[0].category, after[0].id, "Browsing");
    // Restoring twice changes nothing.
    lib.restore_labels().expect("again");
    assert_eq!(by_path(&lib), before);
}

#[test]
fn sidecars_alone_bring_labels_back() {
    let (dir, mut lib) = library();
    let web = lib.create_label(Kind::Category, "Web", None).expect("web");
    let bug = lib.create_label(Kind::Tag, "bug", None).expect("bug");
    lib.set_category(&[1], Some(web)).expect("assign");
    lib.add_tags(&[1, 2], &[bug]).expect("tag");
    let before = by_path(&lib);
    std::fs::write(dir.path().join("c.png.json"), "{ broken").expect("break one");
    let mut lib = rebuild(&dir, lib);
    std::fs::remove_file(dir.path().join(INDEX_DIR).join(DEFINITIONS_FILE)).expect("rm");
    let report = lib.restore_labels().expect("restore");
    assert_eq!(report.unreadable, 1);
    assert_eq!(by_path(&lib), before);
}

#[test]
fn views_filter_sort_and_group_by_category_and_tag() {
    let (_dir, mut lib) = library();
    let web = lib.create_label(Kind::Category, "web", None).expect("web");
    let code = lib
        .create_label(Kind::Category, "Code", None)
        .expect("code");
    let bug = lib.create_label(Kind::Tag, "bug", None).expect("bug");
    lib.set_category(&[1, 4], Some(web)).expect("assign");
    lib.set_category(&[2], Some(code)).expect("assign");
    lib.add_tags(&[2, 3, 4], &[bug]).expect("tag");
    let view = |category, tag| ViewQuery {
        category,
        tag,
        ..ViewQuery::default()
    };
    assert_eq!(
        order(&lib, &view(Some(CategoryFilter::Only(web)), None)),
        [4, 1]
    );
    assert_eq!(
        order(&lib, &view(Some(CategoryFilter::Uncategorised), None)),
        [3]
    );
    assert_eq!(order(&lib, &view(None, Some(bug))), [4, 3, 2]);
    assert_eq!(
        order(&lib, &view(Some(CategoryFilter::Only(web)), Some(bug))),
        [4]
    );

    // None first, then A to Z ignoring case, then by time.
    let sorted = ViewQuery {
        sort: SortBy::Category,
        descending: false,
        ..ViewQuery::default()
    };
    assert_eq!(order(&lib, &sorted), [3, 2, 1, 4]);
    let grouped = lib
        .order(&ViewQuery {
            group: GroupBy::Category,
            ..ViewQuery::default()
        })
        .expect("order");
    let keys: Vec<_> = grouped
        .groups
        .iter()
        .map(|g| (g.key.as_deref(), g.len))
        .collect();
    assert_eq!(keys, [(None, 1), (Some("Code"), 1), (Some("web"), 2)]);
    assert_eq!(grouped.ids, [3, 2, 4, 1]);
}

#[test]
fn names_are_tidied() {
    assert_eq!(clean_name("  a \t b ").expect("ok"), "a b");
    assert!(clean_name("\n").is_err());
    assert_eq!(
        clean_name(&"x".repeat(200)).expect("ok").len(),
        MAX_NAME_CHARS
    );
    assert_eq!(
        from_hex(&to_hex([0x12, 0xab, 0xff])),
        Some([0x12, 0xab, 0xff])
    );
    assert_eq!(from_hex("#12"), None);
}
