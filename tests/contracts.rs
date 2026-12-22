use assert_cmd::Command;
use scopelet::{model::*, pipeline, sources, store::Store};
use serde_json::{Value, json};
use std::fs;
use std::sync::{Arc, atomic::AtomicBool};

fn cli() -> Command {
    Command::new(assert_cmd::cargo::cargo_bin!("scopelet"))
}

#[test]
fn multiline_and_single_line_patterns_keep_all_evidence() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(Some(dir.path().join("cache"))).unwrap();
    let mut data = Dataset::default();
    let text = b"single\nnoise\nstart\nfinish\n";
    sources::ingest(&mut data, &store, "f", text.to_vec(), None, Format::Text).unwrap();
    pipeline::apply(
        &mut data,
        &[Operation::Search {
            patterns: vec!["single".into(), "start\\nfinish".into()],
            all: true,
            regex: true,
            ignore_case: false,
            context: 0,
        }],
    )
    .unwrap();
    assert!(
        data.records
            .iter()
            .any(|r| r.text.contains("start\nfinish"))
    );
    assert!(data.records.iter().any(|r| r.text.contains("single")));
}

#[test]
fn invalid_run_budget_does_not_execute_command() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("must-not-exist");
    cli()
        .args([
            "--cache-dir",
            dir.path().to_str().unwrap(),
            "run",
            "--max-bytes",
            "1",
            "--",
            "touch",
            marker.to_str().unwrap(),
        ])
        .assert()
        .code(2);
    assert!(!marker.exists());
}

/// A command that cannot start is named. The error once told the reader to
/// check doctor for missing adapters, whatever the command was.
#[test]
fn a_command_that_cannot_start_is_named() {
    let dir = tempfile::tempdir().unwrap();
    let run = |mode: &[&str], program: &str| {
        cli()
            .args(["--cache-dir", dir.path().to_str().unwrap()])
            .args(mode)
            .args(["--", program, "argument"])
            .output()
            .unwrap()
    };
    let output = run(&["run"], "no-such-command-xyz");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert!(stderr.contains("start no-such-command-xyz"), "{stderr}");
    assert!(!stderr.contains("adapters"), "{stderr}");
}

/// `run --auto` stands in for the command a host would have run natively: a
/// program that cannot start answers as a shell does, 127 or 126 and one
/// line on stderr, not exit 2 with a JSON error an agent has never seen.
#[cfg(unix)]
#[test]
fn an_automatic_run_answers_like_a_shell_when_its_program_cannot_start() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let run = |program: &str| {
        cli()
            .args(["--cache-dir", dir.path().join("cache").to_str().unwrap()])
            .args(["run", "--auto", "--", program, "argument"])
            .output()
            .unwrap()
    };
    let missing = run("no-such-command-xyz");
    assert_eq!(missing.status.code(), Some(127), "{missing:?}");
    assert_eq!(
        String::from_utf8_lossy(&missing.stderr),
        "scopelet: no-such-command-xyz: command not found\n"
    );
    assert!(missing.stdout.is_empty());

    let script = dir.path().join("not-executable");
    fs::write(&script, "#!/bin/sh\necho ran\n").unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o644)).unwrap();
    let denied = run(script.to_str().unwrap());
    assert_eq!(denied.status.code(), Some(126), "{denied:?}");
    assert!(
        String::from_utf8_lossy(&denied.stderr).ends_with(": permission denied\n"),
        "{denied:?}"
    );
    // Nothing was stored for a command that never ran.
    assert!(!dir.path().join("cache").join("blobs").exists());
}

#[test]
fn run_envelope_fits_budget_and_keeps_late_error() {
    let dir = tempfile::tempdir().unwrap();
    let out = cli()
        .args([
            "--cache-dir",
            dir.path().to_str().unwrap(),
            "run",
            "--max-bytes",
            "1024",
            "--",
            "sh",
            "-c",
            "echo progress; echo late-failure >&2; exit 7",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(7));
    assert!(out.stdout.len() <= 1024, "{} bytes", out.stdout.len());
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["exit_code"], 7);
    assert!(String::from_utf8_lossy(&out.stdout).contains("late-failure"));
}

#[test]
fn source_line_ranges_remain_absolute_and_byte_exact() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(Some(dir.path().join("cache"))).unwrap();
    let mut data = Dataset::default();
    sources::ingest(
        &mut data,
        &store,
        "f",
        "a\r\nbé\r\nc\r\nd\r\n".as_bytes().to_vec(),
        None,
        Format::Text,
    )
    .unwrap();
    pipeline::apply(
        &mut data,
        &[
            Operation::Read { start: 2, end: 4 },
            Operation::Read { start: 3, end: 3 },
        ],
    )
    .unwrap();
    assert_eq!(data.records[0].text, "c\r\n");
    assert_eq!(data.records[0].start_line, Some(3));
}

#[test]
fn repository_scope_applies_ignores_globs_and_binary_policy() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("src")).unwrap();
    fs::write(dir.path().join(".gitignore"), "ignored.txt\n").unwrap();
    fs::write(dir.path().join("ignored.txt"), "secret").unwrap();
    fs::write(dir.path().join("src/a.rs"), "target").unwrap();
    fs::write(dir.path().join("src/b.rs"), "skip").unwrap();
    fs::write(dir.path().join("src/raw.bin"), [0, 1, 2]).unwrap();
    let cache = tempfile::tempdir().unwrap();
    let store = Store::open(Some(cache.path().to_path_buf())).unwrap();
    let data = sources::load(
        &Source::Repo {
            path: dir.path().to_str().unwrap().into(),
            include: vec!["src/**".into()],
            exclude: vec!["src/b.rs".into()],
        },
        &store,
        Arc::new(AtomicBool::new(false)),
    )
    .unwrap();
    assert_eq!(data.records.len(), 1);
    assert_eq!(data.records[0].text, "target");
    assert_eq!(data.skipped.get("binary_or_non_utf8"), Some(&1));
}

#[test]
fn corrupt_snapshot_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(Some(dir.path().to_path_buf())).unwrap();
    let id = store.put("blob", b"original").unwrap();
    fs::write(
        dir.path().join("blobs").join(id.split(':').nth(1).unwrap()),
        b"altered",
    )
    .unwrap();
    assert!(
        store
            .get(&id)
            .unwrap_err()
            .to_string()
            .contains("integrity")
    );
}

#[test]
fn republishing_stored_bytes_reuses_the_item_and_replaces_a_truncated_one() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(Some(dir.path().to_path_buf())).unwrap();
    let bytes = b"original evidence\n".repeat(64);
    let id = store.put("blob", &bytes).unwrap();
    let path = dir.path().join("blobs").join(id.split(':').nth(1).unwrap());
    let published = fs::metadata(&path).unwrap().modified().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(20));
    // Same address and length: the item is reused and marked as used.
    assert_eq!(store.put("blob", &bytes).unwrap(), id);
    assert!(fs::metadata(&path).unwrap().modified().unwrap() > published);
    assert_eq!(store.get(&id).unwrap(), bytes);
    // An interrupted publication leaves a short file: it is replaced, not trusted.
    fs::write(&path, &bytes[..7]).unwrap();
    assert_eq!(store.put("blob", &bytes).unwrap(), id);
    assert_eq!(store.get(&id).unwrap(), bytes);
}

#[test]
fn storing_an_output_again_repairs_its_damaged_original() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(Some(dir.path().to_path_buf())).unwrap();
    // Longer than one read, so damage past the first chunk counts too.
    let bytes = b"original evidence\n".repeat(20_000);
    let blob = store.put("blob", &bytes).unwrap();
    let value = serde_json::json!({"rows": vec!["original evidence"; 20_000]});
    let artifact = store.put_json(&value).unwrap();
    for id in [&blob, &artifact] {
        let (kind, hash) = id.split_once(':').unwrap();
        let path = dir.path().join(format!("{kind}s")).join(hash);
        let intact = fs::read(&path).unwrap();
        for at in [0, intact.len() / 2, intact.len() - 1] {
            let mut altered = intact.clone();
            altered[at] ^= 1;
            fs::write(&path, &altered).unwrap();
            // Read alone, it is rejected; its bytes at hand, it is repaired.
            let error = store.get(id).unwrap_err().to_string();
            assert!(error.contains("integrity"), "{error}");
            let again = match kind {
                "blob" => store.put("blob", &bytes),
                _ => store.put_json(&value),
            };
            assert_eq!(&again.unwrap(), id);
            assert_eq!(store.get(id).unwrap(), intact, "{kind} damaged at {at}");
        }
        // Nothing is left behind by a repair.
        let items = fs::read_dir(path.parent().unwrap()).unwrap();
        let names = items.map(|i| i.unwrap().file_name().into_string().unwrap());
        assert_eq!(
            names
                .filter(|n| !n.starts_with(".git") && n != ".ignore")
                .count(),
            1
        );
    }
}

#[test]
fn empty_results_are_complete_with_a_saved_artifact() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("x.json");
    fs::write(&file, "[]").unwrap();
    let output = cli()
        .args([
            "--cache-dir",
            dir.path().join("cache").to_str().unwrap(),
            "query",
            "--file",
            file.to_str().unwrap(),
            "--format",
            "json",
        ])
        .output()
        .unwrap();
    let v: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(v["total_records"], 0);
    assert_eq!(v["scan_complete"], true);
    assert_eq!(v["display_complete"], true);
    assert!(v["artifact"].as_str().unwrap().starts_with("artifact:"));
}

/// An empty file is a record, so it is counted, but it has no lines: it once
/// claimed lines 1 to 0.
#[test]
fn an_empty_file_is_a_record_without_a_line_range() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    fs::create_dir(&repo).unwrap();
    fs::write(repo.join("empty.txt"), "").unwrap();
    fs::write(repo.join("one.txt"), "hi\n").unwrap();
    let query = |args: &[&str]| -> Value {
        let output = cli()
            .args(["--cache-dir", dir.path().join("cache").to_str().unwrap()])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        serde_json::from_slice(&output.stdout).unwrap()
    };
    let file = repo.join("empty.txt");
    let view = query(&["query", "--file", file.to_str().unwrap()]);
    assert_eq!(view["total_records"], 1, "{view}");
    let record = view["records"][0].as_object().unwrap();
    assert!(record["blob"].as_str().unwrap().starts_with("blob:"));
    for absent in ["start_line", "end_line", "text"] {
        assert!(!record.contains_key(absent), "{absent} in {view}");
    }
    let scan = query(&["query", "--repo", repo.to_str().unwrap()]);
    assert_eq!(scan["records"][0]["source"], "empty.txt", "{scan}");
    assert!(scan["records"][0].get("end_line").is_none(), "{scan}");
    assert_eq!(scan["records"][1]["end_line"], 1, "{scan}");
    let count = query(&["query", "--repo", repo.to_str().unwrap(), "--count"]);
    assert_eq!(count["records"][0]["value"]["count"], 2, "{count}");
    // Its original is recovered like any other, and is empty.
    let raw = cli()
        .args(["--cache-dir", dir.path().join("cache").to_str().unwrap()])
        .args(["expand", record["blob"].as_str().unwrap(), "--raw"])
        .output()
        .unwrap();
    assert!(raw.status.success() && raw.stdout.is_empty(), "{raw:?}");
    let compact = cli()
        .args(["--cache-dir", dir.path().join("cache").to_str().unwrap()])
        .args([
            "query",
            "--file",
            file.to_str().unwrap(),
            "--output",
            "compact",
        ])
        .output()
        .unwrap();
    assert!(compact.status.success(), "{compact:?}");
}

/// Opening a FIFO for reading blocks until something writes to it, and the
/// termination handlers restart the call: a source that is not a regular
/// file must be refused before it is opened, not after.
#[cfg(unix)]
#[test]
fn a_fifo_source_is_refused_instead_of_blocking() {
    let dir = tempfile::tempdir().unwrap();
    let fifo = dir.path().join("pipe");
    let made = std::process::Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .unwrap();
    assert!(made.success());
    for extra in [&["--format", "jsonl", "--count"][..], &[][..]] {
        let output = cli()
            .args([
                "--cache-dir",
                dir.path().join("cache").to_str().unwrap(),
                "query",
                "--file",
                fifo.to_str().unwrap(),
            ])
            .args(extra)
            .timeout(std::time::Duration::from_secs(10))
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{extra:?}: {output:?}");
        assert!(stderr.contains("not a regular file"), "{extra:?}: {stderr}");
    }
}

#[test]
fn unknown_request_fields_fail_instead_of_being_ignored() {
    let dir = tempfile::tempdir().unwrap();
    cli()
        .args([
            "--cache-dir",
            dir.path().to_str().unwrap(),
            "query",
            "--spec",
            "-",
        ])
        .write_stdin(
            json!({"version":1,"source":{"type":"file","path":"not-opened","formatt":"json"}})
                .to_string(),
        )
        .assert()
        .code(2);
}

#[test]
fn oversized_record_has_explicit_recovery_instead_of_stuck_pagination() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(Some(dir.path().to_path_buf())).unwrap();
    let mut data = Dataset::default();
    sources::ingest(
        &mut data,
        &store,
        "large",
        vec![b'x'; 4000],
        None,
        Format::Text,
    )
    .unwrap();
    let view = scopelet::render::render(&data, &store, Mode::Default, 1024, 0).unwrap();
    assert_eq!(view.blocked_record, Some(0));
    assert_eq!(view.next_offset, None);
    assert!(!view.display_complete);
    let recovered: Dataset = store.dataset(&view.artifact).unwrap();
    assert_eq!(recovered.records[0].text.len(), 4000);
}

#[test]
fn regex_line_anchors_preserve_crlf_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(Some(dir.path().to_path_buf())).unwrap();
    let mut data = Dataset::default();
    sources::ingest(
        &mut data,
        &store,
        "f",
        b"noise\r\nexact\r\nother\r\n".to_vec(),
        None,
        Format::Text,
    )
    .unwrap();
    pipeline::apply(
        &mut data,
        &[Operation::Search {
            patterns: vec!["^exact$".into()],
            all: false,
            regex: true,
            ignore_case: false,
            context: 0,
        }],
    )
    .unwrap();
    assert_eq!(data.records[0].text, "exact\r\n");
    assert_eq!(data.records[0].start_line, Some(2));
}

#[test]
fn a_regex_that_can_match_nothing_selects_the_lines_grep_does() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(Some(dir.path().to_path_buf())).unwrap();
    for end in ["\n", "\r\n"] {
        let text = ["alpha", "", "beta", "  ", "", "gamma"].join(end) + end;
        let full = ["alpha", "beta"].join(end) + end;
        for (text, pattern, lines) in [
            (&text, "^$", &[2, 5][..]),
            (&text, r"^\s*$", &[2, 4, 5]),
            (&text, "^(beta)?$", &[2, 3, 5]),
            (&text, "a$|^$", &[1, 2, 3, 5, 6]),
            (&text, "x*", &[1, 2, 3, 4, 5, 6]),
            (&text, "$", &[1, 2, 3, 4, 5, 6]),
            // No empty line: nothing, not the whole text.
            (&full, "^$", &[]),
            (&full, r"^\s*$", &[]),
        ] {
            let mut data = Dataset::default();
            let raw = text.clone().into_bytes();
            sources::ingest(&mut data, &store, "f", raw, None, Format::Text).unwrap();
            pipeline::apply(
                &mut data,
                &[Operation::Search {
                    patterns: vec![pattern.into()],
                    all: false,
                    regex: true,
                    ignore_case: false,
                    context: 0,
                }],
            )
            .unwrap();
            // Neighbouring matches are one window.
            let found: Vec<usize> = data
                .records
                .iter()
                .flat_map(|r| r.start_line.unwrap()..=r.end_line.unwrap())
                .collect();
            assert_eq!(found, lines, "{pattern:?} with {end:?}");
        }
    }
}

#[test]
fn cleanup_retains_old_blob_referenced_by_recent_artifact() {
    use std::time::{Duration, SystemTime};
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(Some(dir.path().to_path_buf())).unwrap();
    let mut data = Dataset::default();
    sources::ingest(
        &mut data,
        &store,
        "f",
        b"original".to_vec(),
        None,
        Format::Text,
    )
    .unwrap();
    let view = scopelet::render::render(&data, &store, Mode::Default, 4096, 0).unwrap();
    let blob = data.snapshots[0].blob.clone();
    let path = dir
        .path()
        .join("blobs")
        .join(blob.split(':').nth(1).unwrap());
    fs::File::open(path)
        .unwrap()
        .set_modified(SystemTime::now() - Duration::from_secs(86400 * 20))
        .unwrap();
    assert_eq!(store.clean(7).unwrap(), 0);
    assert_eq!(store.get(&blob).unwrap(), b"original");
    assert!(store.get(&view.artifact).is_ok());
}

#[cfg(unix)]
#[test]
fn opening_existing_cache_does_not_change_user_directory_permissions() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755)).unwrap();
    Store::open(Some(dir.path().to_path_buf())).unwrap();
    assert_eq!(
        fs::metadata(dir.path()).unwrap().permissions().mode() & 0o777,
        0o755
    );
}

#[test]
fn run_parse_failure_preserves_successful_command_status_and_raw_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let out = cli()
        .args([
            "--cache-dir",
            dir.path().to_str().unwrap(),
            "run",
            "--format",
            "json",
            "--",
            "printf",
            "invalid-json",
        ])
        .output()
        .unwrap();
    assert!(out.status.success());
    let view: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(view["parse_error"].is_string());
    let store = Store::open(Some(dir.path().to_path_buf())).unwrap();
    assert_eq!(
        store.get(view["stdout"].as_str().unwrap()).unwrap(),
        b"invalid-json"
    );
}

#[test]
fn newline_heavy_command_has_bounded_record_overhead_and_exact_original() {
    let dir = tempfile::tempdir().unwrap();
    let out = cli()
        .args([
            "--cache-dir",
            dir.path().to_str().unwrap(),
            "run",
            "--",
            "sh",
            "-c",
            "head -c 240000 /dev/zero | tr '\\000' '\\n'",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let view: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(view["result"]["total_records"].as_u64().unwrap() <= 10_000);
    let store = Store::open(Some(dir.path().to_path_buf())).unwrap();
    assert_eq!(
        store.get(view["stdout"].as_str().unwrap()).unwrap(),
        vec![b'\n'; 240000]
    );
}

#[test]
fn expand_manifest_stays_inside_its_byte_budget() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    fs::create_dir(&repo).unwrap();
    for i in 0..80 {
        fs::write(
            repo.join(format!("module_with_a_fairly_long_name_{i:03}.txt")),
            format!("value {i}\n"),
        )
        .unwrap();
    }
    let cache = dir.path().join("cache");
    let out = cli()
        .args([
            "--cache-dir",
            cache.to_str().unwrap(),
            "query",
            "--repo",
            repo.to_str().unwrap(),
            "--count",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let artifact = serde_json::from_slice::<Value>(&out).unwrap()["artifact"]
        .as_str()
        .unwrap()
        .to_string();

    let manifest = cli()
        .args([
            "--cache-dir",
            cache.to_str().unwrap(),
            "expand",
            &artifact,
            "--manifest",
            "--max-bytes",
            "2048",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    assert!(
        manifest.len() <= 2048,
        "manifest emitted {} bytes over a 2048 byte budget",
        manifest.len()
    );
    let value: Value = serde_json::from_slice(&manifest).unwrap();
    assert_eq!(value["total_snapshots"], json!(80));
    assert!(value["shown_snapshots"].as_u64().unwrap() < 80);
    assert!(value.get("records").is_none());
    assert!(
        value["notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|note| note.as_str().unwrap().contains("Manifest truncated"))
    );
}

#[test]
fn spec_query_rejects_flags_it_would_ignore() {
    let dir = tempfile::tempdir().unwrap();
    let spec = dir.path().join("spec.json");
    let target = dir.path().join("data.txt");
    fs::write(&target, "one\ntwo\n").unwrap();
    fs::write(
        &spec,
        json!({
            "version": 1,
            "source": {"type": "file", "path": target.to_str().unwrap()},
            "operations": [{"op": "count"}]
        })
        .to_string(),
    )
    .unwrap();
    let cache = dir.path().join("cache");
    let base = [
        "--cache-dir",
        cache.to_str().unwrap(),
        "query",
        "--spec",
        spec.to_str().unwrap(),
    ];

    cli().args(base).assert().success();
    for ignored in [
        vec!["--count"],
        vec!["--context", "9"],
        vec!["--format", "json"],
    ] {
        let output = cli()
            .args(base)
            .args(&ignored)
            .assert()
            .failure()
            .get_output()
            .clone();
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("cannot be used with"),
            "{ignored:?} should be rejected next to --spec"
        );
    }
}

#[test]
fn expanding_an_artifact_keeps_it_out_of_age_based_cleanup() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("data.txt");
    fs::write(&target, "alpha\nbeta\n").unwrap();
    let cache = dir.path().join("cache");
    let out = cli()
        .args([
            "--cache-dir",
            cache.to_str().unwrap(),
            "query",
            "--file",
            target.to_str().unwrap(),
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let artifact = serde_json::from_slice::<Value>(&out).unwrap()["artifact"]
        .as_str()
        .unwrap()
        .to_string();
    let stored = cache
        .join("artifacts")
        .join(artifact.split_once(':').unwrap().1);
    let stale = std::time::SystemTime::now() - std::time::Duration::from_secs(10 * 86400);
    fs::File::options()
        .write(true)
        .open(&stored)
        .unwrap()
        .set_modified(stale)
        .unwrap();

    cli()
        .args(["--cache-dir", cache.to_str().unwrap(), "expand", &artifact])
        .assert()
        .success();

    let removed = cli()
        .args([
            "--cache-dir",
            cache.to_str().unwrap(),
            "clean",
            "--older-days",
            "7",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    assert_eq!(
        serde_json::from_slice::<Value>(&removed).unwrap()["removed_items"],
        json!(0),
        "a just-expanded artifact must survive cleanup"
    );
}

#[test]
fn cached_evidence_does_not_reenter_hidden_repository_searches() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join(".git")).unwrap();
    fs::write(dir.path().join("worker.py"), "sentinel explicit zero\n").unwrap();
    let store = Store::open(Some(dir.path().join("scopelet-cache"))).unwrap();
    let blob = store.put("blob", b"sentinel noisy output\n").unwrap();
    store.put("artifact", b"sentinel saved metadata\n").unwrap();
    // The same ignore walker backs native Scopelet traversal and ripgrep.
    // Hidden entries remain enabled, as in the observed `rg --hidden` failure.
    let matches: Vec<_> = ignore::WalkBuilder::new(dir.path())
        .hidden(false)
        .build()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_some_and(|kind| kind.is_file()))
        .filter(|entry| {
            fs::read_to_string(entry.path())
                .unwrap_or_default()
                .contains("sentinel")
        })
        .map(|entry| entry.path().to_path_buf())
        .collect();
    assert_eq!(matches, vec![dir.path().join("worker.py")]);
    assert_eq!(store.get(&blob).unwrap(), b"sentinel noisy output\n");
    store.clean(0).unwrap();
    for folder in ["blobs", "artifacts"] {
        for marker in [".ignore", ".gitignore"] {
            assert_eq!(
                fs::read(store.root.join(folder).join(marker)).unwrap(),
                b"*\n"
            );
        }
    }
}

#[test]
fn cache_exclusions_preserve_existing_rules_and_unrelated_root_files() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("blobs")).unwrap();
    fs::write(dir.path().join("blobs/.ignore"), "user rules\n").unwrap();
    fs::write(dir.path().join(".gitignore"), "root rules\n").unwrap();
    fs::write(dir.path().join("source.py"), "user code\n").unwrap();
    Store::open(Some(dir.path().to_path_buf())).unwrap();
    assert_eq!(
        fs::read(dir.path().join("blobs/.ignore")).unwrap(),
        b"user rules\n"
    );
    assert_eq!(
        fs::read(dir.path().join(".gitignore")).unwrap(),
        b"root rules\n"
    );
    assert!(!dir.path().join(".ignore").exists());
    assert_eq!(
        fs::read(dir.path().join("source.py")).unwrap(),
        b"user code\n"
    );
}

#[cfg(unix)]
#[test]
fn cache_exclusions_do_not_follow_existing_marker_symlinks() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("blobs")).unwrap();
    let outside = dir.path().join("outside");
    fs::write(&outside, "keep\n").unwrap();
    std::os::unix::fs::symlink(&outside, dir.path().join("blobs/.ignore")).unwrap();
    std::os::unix::fs::symlink(
        dir.path().join("missing"),
        dir.path().join("blobs/.gitignore"),
    )
    .unwrap();
    Store::open(Some(dir.path().to_path_buf())).unwrap();
    assert_eq!(fs::read(outside).unwrap(), b"keep\n");
    assert!(!dir.path().join("missing").exists());
}

#[cfg(unix)]
#[test]
fn old_readonly_cache_without_markers_remains_readable() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(Some(dir.path().to_path_buf())).unwrap();
    let id = store.put("blob", b"immutable original\n").unwrap();
    for folder in ["blobs", "artifacts"] {
        let directory = dir.path().join(folder);
        for marker in [".ignore", ".gitignore"] {
            fs::remove_file(directory.join(marker)).unwrap();
        }
        fs::set_permissions(directory, fs::Permissions::from_mode(0o555)).unwrap();
    }
    let result = Store::open(Some(dir.path().to_path_buf())).and_then(|store| store.get(&id));
    for folder in ["blobs", "artifacts"] {
        let directory = dir.path().join(folder);
        assert_eq!(
            fs::metadata(&directory).unwrap().permissions().mode() & 0o777,
            0o555
        );
        fs::set_permissions(directory, fs::Permissions::from_mode(0o700)).unwrap();
    }
    assert_eq!(result.unwrap(), b"immutable original\n");
}

/// Runs `args` in `dir` with a cache outside of what they read.
fn in_project(dir: &std::path::Path, args: &[&str]) -> std::process::Output {
    cli()
        .current_dir(dir.join("project"))
        .arg("--cache-dir")
        .arg(dir.join("cache"))
        .args(args)
        .output()
        .unwrap()
}

/// JSON cut inside a string, behind the backslash of an escape.
const CUT: [(&[u8], &str); 3] = [
    (b"\"\\", "json"),
    (b"{\"a\":\"b\\", "json"),
    (b"{\"a\":1}\n{\"b\":\"\\", "jsonl"),
];

/// It is an error with a message, like any other invalid JSON.
#[test]
fn a_query_of_json_cut_inside_an_escape_is_a_structured_error() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("project")).unwrap();
    for (raw, format) in CUT {
        fs::write(dir.path().join("project/bad.json"), raw).unwrap();
        let args = ["query", "--file", "bad.json", "--format", format];
        let output = in_project(dir.path(), &args);
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        let error: Value = serde_json::from_slice(&output.stderr).expect("a JSON error");
        assert!(error["error"].as_str().unwrap().contains("JSON"), "{error}");
    }
}

/// A run keeps its command's status and says that the output did not parse.
#[test]
fn a_run_that_prints_json_cut_inside_an_escape_says_so() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("project")).unwrap();
    for (raw, format) in CUT {
        fs::write(dir.path().join("project/bad.json"), raw).unwrap();
        let args = ["run", "--format", format, "--", "cat", "bad.json"];
        let output = in_project(dir.path(), &args);
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        let view: Value = serde_json::from_slice(&output.stdout).expect("not the native output");
        assert_eq!(view["exit_code"], 0);
        let error = view["parse_error"].as_str().unwrap();
        assert!(error.contains("JSON"), "{error}");
    }
}

/// A repository search keeps the originals of the files it found something
/// in. Behind the last newline there is no line for `^$` to match.
#[test]
fn a_search_for_empty_lines_stores_only_files_that_have_one() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    fs::create_dir(&project).unwrap();
    fs::write(project.join("full.txt"), "alpha\n").unwrap();
    fs::write(project.join("crlf.txt"), "alpha\r\n").unwrap();
    fs::write(project.join("nothing.txt"), "").unwrap();
    let search = |find: &[&str]| {
        let mut args = vec!["query", "--repo", ".", "--regex", "--context", "0"];
        args.extend(find);
        let output = in_project(dir.path(), &args);
        assert!(output.status.success(), "{output:?}");
        let view: Value = serde_json::from_slice(&output.stdout).unwrap();
        let blobs = fs::read_dir(dir.path().join("cache/blobs"))
            .unwrap()
            .filter(|e| e.as_ref().unwrap().file_name().len() == 64)
            .count();
        (view["records"].as_array().unwrap().len(), blobs)
    };
    assert_eq!(search(&["--find", "^$"]), (0, 0));
    assert_eq!(search(&["--find", "^$", "--find", "beta"]), (0, 0));
    fs::write(project.join("gap.txt"), "alpha\n\nbeta\n").unwrap();
    assert_eq!(search(&["--find", "^$"]), (1, 1));
}

/// A file must hold every pattern of an `all` search, on lines of its own.
#[test]
fn a_search_for_all_patterns_does_not_count_the_place_behind_the_last_line() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(Some(dir.path().join("cache"))).unwrap();
    for (text, found) in [("alpha\n", 0), ("alpha\r\n", 0), ("alpha\n\n", 1)] {
        let mut data = Dataset::default();
        let raw = text.as_bytes().to_vec();
        sources::ingest(&mut data, &store, "f", raw, None, Format::Text).unwrap();
        let operation = Operation::Search {
            patterns: vec!["alpha".into(), "^$".into()],
            all: true,
            regex: true,
            ignore_case: false,
            context: 0,
        };
        pipeline::apply(&mut data, &[operation]).unwrap();
        assert_eq!(data.records.len(), found, "{text:?}");
    }
}

/// Numbers are compared by value whatever the size of their exponent.
#[test]
fn numbers_with_exponents_of_any_size_compare_by_value() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("project")).unwrap();
    let count = |value: &str, equals: &str| {
        let line = format!("{{\"v\":{value}}}\n");
        fs::write(dir.path().join("project/a.jsonl"), line).unwrap();
        let output = in_project(
            dir.path(),
            &[
                "query", "--file", "a.jsonl", "--format", "jsonl", "--filter", "/v", "--equals",
                equals, "--count",
            ],
        );
        assert!(output.status.success(), "{output:?}");
        let view: Value = serde_json::from_slice(&output.stdout).unwrap();
        view["records"][0]["value"]["count"].as_u64().unwrap()
    };
    assert_eq!(count("10e9223372036854775807", "1e9223372036854775808"), 1);
    assert_eq!(
        count("0.1e-9223372036854775808", "1e-9223372036854775809"),
        1
    );
    assert_eq!(count("1e9223372036854775807", "1e9223372036854775808"), 0);
}
