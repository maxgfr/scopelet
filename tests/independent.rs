use scopelet::{
    model::{Dataset, Format, Mode, Operation, Record, Source},
    pipeline, process, render, sources,
    store::Store,
};
use serde_json::{Value, json};
use std::process::Command;
use std::sync::{Arc, atomic::AtomicBool};
use std::time::Duration;
use tempfile::{TempDir, tempdir};

fn test_store() -> (TempDir, Store) {
    let dir = tempdir().expect("temporary directory");
    let store = Store::open(Some(dir.path().join("cache"))).expect("store");
    (dir, store)
}

fn cancel() -> Arc<AtomicBool> {
    Arc::new(AtomicBool::new(false))
}

#[test]
fn search_all_patterns_across_lines_and_merges_overlapping_context() {
    let (dir, store) = test_store();
    let path = dir.path().join("notes.txt");
    std::fs::write(&path, "before\nalpha\nbeta\nafter\n").expect("fixture");
    let source = Source::File {
        path: path.to_string_lossy().into_owned(),
        format: Format::Text,
    };
    let mut data = sources::load(&source, &store, cancel()).expect("load");

    pipeline::apply(
        &mut data,
        &[Operation::Search {
            patterns: vec!["alpha".into(), "beta".into()],
            all: true,
            regex: false,
            ignore_case: false,
            context: 1,
        }],
    )
    .expect("search");

    assert_eq!(data.records.len(), 1, "overlapping context should merge");
    let record = &data.records[0];
    assert_eq!(record.start_line, Some(1));
    assert_eq!(record.end_line, Some(4));
    assert_eq!(record.text, "before\nalpha\nbeta\nafter\n");
}

#[test]
fn regex_search_can_match_across_physical_lines() {
    let (dir, store) = test_store();
    let path = dir.path().join("notes.txt");
    let original = "prefix\nalpha\nbeta\nsuffix\n";
    std::fs::write(&path, original).expect("fixture");
    let source = Source::File {
        path: path.to_string_lossy().into_owned(),
        format: Format::Text,
    };
    let mut data = sources::load(&source, &store, cancel()).expect("load");

    pipeline::apply(
        &mut data,
        &[Operation::Search {
            patterns: vec!["alpha\\nbeta".into()],
            all: false,
            regex: true,
            ignore_case: false,
            context: 0,
        }],
    )
    .expect("search");

    assert_eq!(data.records.len(), 1);
    assert_eq!(data.records[0].text, original);
    assert_eq!(data.records[0].start_line, Some(1));
    assert_eq!(data.records[0].end_line, Some(4));
}

#[test]
fn json_operations_preserve_large_numbers_and_distinguish_missing_from_null() {
    let (dir, store) = test_store();
    let path = dir.path().join("records.json");
    std::fs::write(
        &path,
        r#"[{"id":9007199254740993,"group":"x","value":null},{"id":9007199254740993,"group":"x"},{"id":9007199254740994,"group":"y","value":null}]"#,
    )
    .expect("fixture");
    let source = Source::File {
        path: path.to_string_lossy().into_owned(),
        format: Format::Json,
    };

    let mut projected = sources::load(&source, &store, cancel()).expect("load");
    pipeline::apply(
        &mut projected,
        &[Operation::Project {
            pointers: vec!["/id".into(), "/group".into()],
        }],
    )
    .expect("project");
    let projected_id = projected.records[0]
        .value
        .as_ref()
        .unwrap()
        .get("/id")
        .unwrap();
    assert_eq!(projected_id.to_string(), "9007199254740993");

    let mut grouped = sources::load(&source, &store, cancel()).expect("load");
    pipeline::apply(
        &mut grouped,
        &[Operation::Group {
            pointer: "/id".into(),
            order: Default::default(),
        }],
    )
    .expect("group");
    let keys: Vec<String> = grouped
        .records
        .iter()
        .map(|record| {
            record
                .value
                .as_ref()
                .unwrap()
                .get("key")
                .unwrap()
                .to_string()
        })
        .collect();
    assert_eq!(keys, vec!["9007199254740993", "9007199254740994"]);

    let mut nulls = sources::load(&source, &store, cancel()).expect("load");
    pipeline::apply(
        &mut nulls,
        &[Operation::Filter {
            pointer: "/value".into(),
            equals: Value::Null,
        }],
    )
    .expect("filter explicit null");
    assert_eq!(nulls.records.len(), 2);

    let mut missing = sources::load(&source, &store, cancel()).expect("load");
    pipeline::apply(
        &mut missing,
        &[Operation::Filter {
            pointer: "/value".into(),
            equals: json!(1),
        }],
    )
    .expect("filter missing value");
    assert!(missing.records.is_empty());
}

#[test]
fn malformed_jsonl_does_not_leave_partial_records_for_an_aggregate() {
    let (_dir, store) = test_store();
    let mut data = Dataset::default();
    let error = sources::ingest(
        &mut data,
        &store,
        "fixture.jsonl",
        br#"{"group":"ok"}
not-json
{"group":"later"}
"#
        .to_vec(),
        None,
        Format::Jsonl,
    )
    .expect_err("malformed JSONL must fail");

    assert!(format!("{error:#}").contains("malformed JSONL at fixture.jsonl:2"));
    assert!(
        data.records.is_empty(),
        "a caller must not be able to aggregate records before the malformed line"
    );
}

#[test]
fn render_budget_pages_and_artifact_expansion() {
    let (_dir, store) = test_store();
    let data = Dataset {
        records: (0..64)
            .map(|i| Record::derived(json!({"id": i, "payload": "fixed"})))
            .collect(),
        ..Dataset::default()
    };

    let first = render::render(&data, &store, Mode::Default, 1024, 0).expect("first page");
    assert!(first.shown_records > 0);
    assert!(first.shown_records < first.total_records);
    let next = first.next_offset.expect("next page");
    assert_eq!(next, first.shown_records);
    assert!(!first.display_complete);

    let artifact_data: Dataset = store.dataset(&first.artifact).unwrap();
    let second =
        render::render(&artifact_data, &store, Mode::Default, 4096, next).expect("expanded page");
    assert_eq!(second.offset, next);
    assert!(second.shown_records > 0);
    assert_eq!(second.records[0].value.as_ref().unwrap()["id"], json!(next));
}

#[test]
fn ultra_mode_marks_long_text_as_abridged() {
    let (_dir, store) = test_store();
    let mut data = Dataset::default();
    data.records.push(Record {
        source: "long.txt".into(),
        blob: None,
        start_line: Some(1),
        end_line: Some(20),
        text: (1..=20)
            .map(|i| format!("line {i}: {}\n", "x".repeat(80)))
            .collect(),
        value: None,
        omitted_lines: None,
        text_truncated: false,
    });

    let view = render::render(&data, &store, Mode::Ultra, 4096, 0).expect("ultra view");
    assert!(!view.display_complete);
    assert_eq!(view.records.len(), 1);
    assert_eq!(view.records[0].omitted_lines, Some(12));
    assert!(view.records[0].text.lines().count() <= 8);
    assert!(view.notes.iter().any(|note| note.contains("Partial view")));
}

#[test]
fn stale_artifact_is_rejected_after_source_changes() {
    let (dir, store) = test_store();
    let path = dir.path().join("source.txt");
    std::fs::write(&path, "original\n").expect("fixture");
    let source = Source::File {
        path: path.to_string_lossy().into_owned(),
        format: Format::Text,
    };
    let data = sources::load(&source, &store, cancel()).expect("load");
    let view = render::render(&data, &store, Mode::Default, 4096, 0).expect("render");
    std::fs::write(&path, "changed\n").expect("mutate fixture");

    let artifact = Source::Artifact { id: view.artifact };
    let error = sources::load(&artifact, &store, cancel()).expect_err("stale artifact");
    assert!(format!("{error:#}").contains("source changed or unavailable"));
}

#[test]
fn cache_references_reject_path_traversal() {
    let (_dir, store) = test_store();
    for id in [
        "blob:../outside",
        "blob:../../../../etc/passwd",
        "../artifacts/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "unknown:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    ] {
        assert!(
            store.get(id).is_err(),
            "cache reference should be rejected: {id}"
        );
    }
}

#[test]
fn failed_command_preserves_raw_stdout_and_stderr() {
    let cancel = cancel();
    let mut command = Command::new("sh");
    command.args(["-c", "printf '\\001\\002'; printf '\\003\\004' >&2; exit 7"]);
    let result =
        process::capture(&mut command, Duration::from_secs(2), 1024, cancel).expect("capture");

    assert_eq!(process::exit_code(&result), 7);
    assert_eq!(result.stdout, vec![1, 2]);
    assert_eq!(result.stderr, vec![3, 4]);
    assert!(!result.timed_out);
    assert!(!result.capped);
}

#[test]
fn timed_out_command_is_killed_and_gets_timeout_exit_code() {
    let cancel = cancel();
    let mut command = Command::new("sh");
    command.args(["-c", "sleep 2; printf late"]);
    let result =
        process::capture(&mut command, Duration::from_millis(40), 1024, cancel).expect("capture");

    assert!(result.timed_out);
    assert_eq!(process::exit_code(&result), 124);
    assert!(
        result.stdout.is_empty(),
        "timed-out child output should be bounded"
    );
}

#[test]
fn clean_tolerates_foreign_files_and_reaps_stale_temporaries() {
    let (_dir, store) = test_store();
    let blob = store.put("blob", b"kept original\n").expect("blob");
    let artifacts = store.root.join("artifacts");
    // A desktop indexer file and a temporary from a write that was killed.
    std::fs::write(artifacts.join(".DS_Store"), b"finder").expect("foreign file");
    std::fs::write(
        store
            .root
            .join("blobs")
            .join(".scopelet-write-ABCDEF123456"),
        b"partial",
    )
    .expect("temporary");
    // `last` is written through a temporary in the cache root itself.
    let root_temporary = store.root.join(".scopelet-write-abcdef123456");
    std::fs::write(&root_temporary, b"artifact:partial").expect("root temporary");
    std::fs::write(store.root.join("notes.txt"), b"mine").expect("root foreign file");
    store.set_last("artifact:kept");

    let removed = store
        .clean(0)
        .expect("clean must not fail on foreign names");

    assert_eq!(
        removed, 3,
        "the orphan blob and the stale temporaries, the root's included"
    );
    assert!(!root_temporary.exists(), "a killed `last` write is reaped");
    assert!(store.root.join("notes.txt").exists());
    assert!(store.root.join("last").exists());
    assert!(
        artifacts.join(".DS_Store").exists(),
        "files that are not cache items are left alone"
    );
    assert!(store.get(&blob).is_err(), "unreferenced blob was removed");
    assert_eq!(store.clean(0).expect("second clean"), 0);
}

#[test]
fn clean_preserves_unrecognized_temporary_names_in_both_directories() {
    let (_dir, store) = test_store();
    // The last one has the length of a content hash but not its lowercase
    // spelling: the store never wrote it, so it is not a cache item either.
    let capitals = "A".repeat(64);
    let names = [
        ".tmp-user-notes",
        ".tmpABCDEF",
        ".scopelet-write-notes",
        capitals.as_str(),
    ];
    for kind in ["blobs", "artifacts"] {
        for name in names {
            std::fs::write(store.root.join(kind).join(name), b"foreign data").unwrap();
        }
    }
    assert_eq!(store.clean(0).unwrap(), 0);
    for kind in ["blobs", "artifacts"] {
        for name in names {
            assert_eq!(
                std::fs::read(store.root.join(kind).join(name)).unwrap(),
                b"foreign data"
            );
        }
    }
}

#[test]
fn clean_keeps_originals_of_a_surviving_artifact_next_to_foreign_files() {
    let (_dir, store) = test_store();
    let mut data = Dataset::default();
    sources::ingest(
        &mut data,
        &store,
        "f",
        b"keep me\n".to_vec(),
        None,
        Format::Text,
    )
    .expect("ingest");
    let view = render::render(&data, &store, Mode::Default, 4096, 0).expect("render");
    std::fs::write(store.root.join("artifacts").join("notes.txt"), b"note").expect("foreign file");

    assert_eq!(store.clean(7).expect("clean"), 0);
    assert!(store.get(&view.artifact).is_ok());
    assert!(store.get(data.records[0].blob.as_ref().unwrap()).is_ok());
}

#[test]
fn ultra_never_ships_an_empty_record_for_an_oversized_line() {
    let (_dir, store) = test_store();
    let mut data = Dataset::default();
    data.records.push(Record {
        source: "minified.js".into(),
        blob: None,
        start_line: Some(1),
        end_line: Some(2),
        text: format!("{}\ntail\n", "y".repeat(4096)),
        value: None,
        omitted_lines: None,
        text_truncated: false,
    });

    let view = render::render(&data, &store, Mode::Ultra, 4096, 0).expect("ultra view");

    assert_eq!(view.shown_records, 1);
    let record = &view.records[0];
    assert!(!record.text.is_empty(), "a counted record must carry text");
    assert!(record.text_truncated, "the cut inside a line is reported");
    assert_eq!(record.text.len(), 1024);
    assert_eq!(record.end_line, Some(1));
    assert_eq!(record.omitted_lines, Some(1));
    assert!(!view.display_complete);
    assert!(
        view.notes
            .iter()
            .any(|note| note.contains("Ultra cut a line"))
    );
}

#[test]
fn ultra_cuts_an_oversized_line_on_a_character_boundary() {
    let (_dir, store) = test_store();
    let mut data = Dataset::default();
    data.records.push(Record {
        source: "wide.txt".into(),
        blob: None,
        start_line: Some(1),
        end_line: Some(1),
        text: format!("{}\n", "é".repeat(1000)),
        value: None,
        omitted_lines: None,
        text_truncated: false,
    });

    let view = render::render(&data, &store, Mode::Ultra, 4096, 0).expect("ultra view");

    let text = &view.records[0].text;
    assert!(text.chars().all(|c| c == 'é'));
    assert_eq!(text.len(), 1024);
    assert_eq!(view.records[0].omitted_lines, Some(0));
}

#[test]
fn paging_a_stored_artifact_writes_no_new_cache_items() {
    let (_dir, store) = test_store();
    let mut data = Dataset::default();
    let text: String = (1..=200).map(|i| format!("{{\"id\":{i}}}\n")).collect();
    sources::ingest(
        &mut data,
        &store,
        "f",
        text.into_bytes(),
        None,
        Format::Jsonl,
    )
    .expect("ingest");
    let first = render::render(&data, &store, Mode::Default, 1024, 0).expect("first page");
    let before = std::fs::read_dir(store.root.join("artifacts"))
        .expect("artifacts")
        .count();

    let next = first.next_offset.expect("more records");
    let second = render::render_stored(&data, first.artifact.clone(), Mode::Default, 1024, next)
        .expect("second page");

    assert_eq!(second.artifact, first.artifact);
    assert_eq!(second.offset, next);
    assert_eq!(
        std::fs::read_dir(store.root.join("artifacts"))
            .expect("artifacts")
            .count(),
        before,
        "paging must not persist another copy of the dataset"
    );
}

fn age(path: &std::path::Path, days: u64) {
    let when = std::time::SystemTime::now() - Duration::from_secs(days * 86400);
    std::fs::File::options()
        .write(true)
        .open(path)
        .expect("cache item")
        .set_modified(when)
        .expect("set mtime");
}

/// An artifact and its original, both stored by `render`.
fn stored(store: &Store, text: &str) -> (String, String) {
    let mut data = Dataset::default();
    sources::ingest(
        &mut data,
        store,
        "f",
        text.as_bytes().to_vec(),
        None,
        Format::Text,
    )
    .expect("ingest");
    let view = render::render(&data, store, Mode::Default, 4096, 0).expect("render");
    (view.artifact, data.snapshots[0].blob.clone())
}

fn item(store: &Store, id: &str) -> std::path::PathBuf {
    let (kind, hash) = id.split_once(':').unwrap();
    store
        .root
        .join(if kind == "blob" { "blobs" } else { "artifacts" })
        .join(hash)
}

#[test]
fn clean_reports_bytes_and_removes_corrupt_artifacts() {
    let (_dir, store) = test_store();
    let (artifact, blob) = stored(&store, "keep me\n");
    let (old, old_blob) = stored(&store, "old evidence\n");
    age(&item(&store, &old), 30);
    age(&item(&store, &old_blob), 30);
    let old_bytes = std::fs::metadata(item(&store, &old)).unwrap().len()
        + std::fs::metadata(item(&store, &old_blob)).unwrap().len();

    let report = store.clean_with(7, None).expect("clean");
    assert_eq!(report.removed_items, 2);
    assert_eq!(report.removed_bytes, old_bytes);
    assert_eq!(report.corrupt, 0);
    assert!(report.kept_bytes > 0);

    // A surviving artifact whose bytes no longer match its name is removed.
    std::fs::write(item(&store, &artifact), b"{\"schema_version\":1}").unwrap();
    let report = store.clean_with(7, None).expect("clean");
    assert_eq!(report.corrupt, 1);
    assert!(!item(&store, &artifact).exists());
    // Its original was modified recently: it waits for the age limit.
    assert!(store.get(&blob).is_ok());
}

#[test]
fn clean_keeps_an_unreadable_artifact_and_every_original() {
    let (_dir, store) = test_store();
    // Intact (its name is its hash) but from a newer schema.
    let future = br#"{"schema_version":9,"records_from":"elsewhere"}"#;
    let future_id = store.put("artifact", future).expect("artifact");
    let orphan = store.put("blob", b"orphan original\n").expect("blob");
    age(&item(&store, &orphan), 30);

    let report = store.clean_with(7, None).expect("clean continues");
    assert_eq!(report.corrupt, 0);
    assert!(store.get(&future_id).is_ok(), "unreadable artifact kept");
    assert!(
        store.get(&orphan).is_ok(),
        "originals kept: references unknown"
    );

    std::fs::remove_file(item(&store, &future_id)).unwrap();
    assert_eq!(store.clean_with(7, None).expect("clean").removed_items, 1);
    assert!(store.get(&orphan).is_err());
}

#[test]
fn clean_max_size_evicts_least_recently_used_but_never_recent_items() {
    let (_dir, store) = test_store();
    let (oldest, oldest_blob) = stored(&store, &"oldest evidence\n".repeat(100));
    let (older, older_blob) = stored(&store, &"older evidence\n".repeat(100));
    let (recent, recent_blob) = stored(&store, &"recent evidence\n".repeat(100));
    // The oldest original predates its artifact: it waits until the artifact
    // naming it goes, then goes too.
    age(&item(&store, &oldest_blob), 4);
    age(&item(&store, &oldest), 3);
    age(&item(&store, &older_blob), 2);
    age(&item(&store, &older), 2);
    let size = |id: &str| std::fs::metadata(item(&store, id)).unwrap().len();
    let keep = size(&older) + size(&older_blob) + size(&recent) + size(&recent_blob);

    let report = store.clean_with(7, Some(keep)).expect("clean");
    assert_eq!(report.removed_items, 2);
    assert_eq!(report.kept_bytes, keep);
    assert!(store.get(&oldest).is_err() && store.get(&oldest_blob).is_err());
    assert!(store.dataset(&older).is_ok());

    // Even a zero limit never touches what was modified within the hour.
    let report = store.clean_with(7, Some(0)).expect("clean");
    assert_eq!(report.removed_items, 2);
    assert!(store.dataset(&recent).is_ok());
    assert!(store.get(&recent_blob).is_ok());
}

/// The cache no longer grows for ever, and nothing a recent view names goes.
#[test]
fn a_cache_is_cleaned_by_itself_once_a_day_and_keeps_what_recent_views_name() {
    let dir = tempdir().unwrap();
    let store = Store::open(Some(dir.path().join("cache"))).unwrap();
    let sessions = dir.path().join("config/sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    let marker = sessions.join("a".repeat(64));
    std::fs::write(&marker, b"\"default\"").unwrap();
    age(&marker, 40);
    let (old, old_blob) = stored(&store, "old evidence\n");
    let (recent, shared) = stored(&store, "evidence of a recent view\n");
    let orphan = store.put("blob", b"unreferenced but recent\n").unwrap();
    for id in [&old, &old_blob, &shared] {
        age(&item(&store, id), 40);
    }
    age(&item(&store, &recent), 10);
    let compress = |switch: &str| {
        let output = assert_cmd::Command::new(assert_cmd::cargo::cargo_bin!("scopelet"))
            .env("SCOPELET_CONFIG_DIR", dir.path().join("config"))
            .env("SCOPELET_CACHE_DIR", &store.root)
            .env("SCOPELET_AUTO_CLEAN", switch)
            .arg("compress")
            .write_stdin("small\n")
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert_eq!(output.stdout, b"small\n");
    };
    let stamp = store.root.join("last-clean");
    // Turned off, then seen for the first time, then seen today already.
    compress("0");
    assert!(!stamp.exists());
    compress("");
    assert!(stamp.exists());
    compress("");
    assert!(store.get(&old).is_ok() && store.get(&old_blob).is_ok());

    age(&stamp, 2);
    compress("");
    assert!(store.get(&old).is_err() && store.get(&old_blob).is_err());
    assert!(store.dataset(&recent).is_ok(), "used ten days ago");
    assert!(store.get(&shared).is_ok(), "named by a kept artifact");
    assert!(store.get(&orphan).is_ok());
    assert!(!marker.exists());
    let report: Value = serde_json::from_slice(&std::fs::read(&stamp).unwrap()).unwrap();
    assert_eq!(report["removed_items"], 2, "{report}");

    // No item is as large as these files with the name of one: they are not
    // Scopelet's, and removing what is does not make room for them.
    let blobs = store.root.join("blobs");
    let sparse = |name: char, size: u64, days: u64| {
        let path = blobs.join(name.to_string().repeat(64));
        std::fs::File::create(&path).unwrap().set_len(size).unwrap();
        age(&path, days);
        path
    };
    let large = [sparse('a', 1 << 30, 8), sparse('b', 3 << 30, 60)];
    let unused = store.put("blob", b"unused for a week\n").unwrap();
    let used = store.put("blob", b"used this week\n").unwrap();
    age(&item(&store, &unused), 8);
    age(&item(&store, &used), 6);
    age(&stamp, 2);
    compress("");
    assert!(store.get(&unused).is_ok(), "the cache is small");
    assert!(store.dataset(&recent).is_ok());
    assert!(large.iter().all(|path| path.exists()), "not Scopelet's");

    // Over the size limit, what was not used for a week goes, no more.
    for name in "123456789".chars() {
        sparse(name, 256 << 20, 1);
    }
    age(&stamp, 2);
    compress("");
    assert!(store.get(&unused).is_err() && store.get(&used).is_ok());
    assert!(store.get(&shared).is_err(), "its artifact was evicted too");
}

#[test]
fn clean_command_reports_and_purges_aged_session_markers() {
    let dir = tempdir().unwrap();
    let sessions = dir.path().join("config/sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    let (old, fresh) = ("a".repeat(64), "b".repeat(64));
    for name in [&old, &fresh, &"notes".to_owned()] {
        std::fs::write(sessions.join(name), b"\"default\"").unwrap();
    }
    age(&sessions.join(&old), 30);
    age(&sessions.join("notes"), 30);
    // Changes left for a context go at the same age.
    std::fs::create_dir(sessions.join("pending")).unwrap();
    let (left, waiting) = (
        sessions.join(format!("pending/{old}-{:020}-1", 1)),
        sessions.join(format!("pending/{fresh}-{:020}-1", 2)),
    );
    for path in [&left, &waiting] {
        std::fs::write(path, br#"{"shown":["00112233445566ff"]}"#).unwrap();
    }
    age(&left, 30);
    let run = |args: &[&str]| {
        assert_cmd::Command::new(assert_cmd::cargo::cargo_bin!("scopelet"))
            .env("SCOPELET_CONFIG_DIR", dir.path().join("config"))
            .arg("--cache-dir")
            .arg(dir.path().join("cache"))
            .args(args)
            .output()
            .unwrap()
    };
    let output = run(&["clean", "--max-size", "1G"]);
    assert!(output.status.success(), "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["sessions_removed"], 1);
    for field in ["removed_items", "removed_bytes", "kept_bytes", "corrupt"] {
        assert!(report[field].is_u64(), "{field} in {report}");
    }
    assert!(!sessions.join(&old).exists());
    assert!(sessions.join(&fresh).exists() && sessions.join("notes").exists());
    assert!(!left.exists() && waiting.exists());

    let output = run(&["clean", "--max-size", "12X"]);
    assert!(!output.status.success());
}
