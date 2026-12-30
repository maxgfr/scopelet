//! Repository scans: files are read on worker threads but assembled in path
//! order, and only files that produced a record keep their original.
use serde_json::{Value, json};
use std::path::Path;

fn cli(cache: &Path, workers: &str, args: &[&str], stdin: Option<&str>) -> std::process::Output {
    let mut command = assert_cmd::Command::new(assert_cmd::cargo::cargo_bin!("scopelet"));
    command
        .env("SCOPELET_WORKERS", workers)
        .arg("--cache-dir")
        .arg(cache)
        .args(args);
    if let Some(stdin) = stdin {
        command.write_stdin(stdin.to_owned());
    }
    command.output().unwrap()
}

fn ok(output: std::process::Output) -> Value {
    assert!(output.status.success(), "{output:?}");
    serde_json::from_slice(&output.stdout).unwrap()
}

/// `count` files; every tenth mentions the needle.
fn repo(root: &Path, count: usize) {
    for i in 0..count {
        let dir = root.join(format!("d{}", i % 7));
        std::fs::create_dir_all(&dir).unwrap();
        let body = if i % 10 == 0 {
            format!("file {i}\nneedle here {i}\n")
        } else {
            format!("file {i}\nhay only {i}\n")
        };
        std::fs::write(dir.join(format!("f{i:04}.txt")), body).unwrap();
    }
}

fn blobs(cache: &Path) -> usize {
    std::fs::read_dir(cache.join("blobs"))
        .unwrap()
        .filter(|e| e.as_ref().unwrap().file_name().len() == 64)
        .count()
}

#[test]
fn parallel_and_serial_scans_produce_the_same_artifact() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    repo(&root, 2000);
    let root = root.to_str().unwrap();
    let args = [
        "query",
        "--repo",
        root,
        "--find",
        "needle",
        "--max-bytes",
        "65536",
    ];
    let serial = cli(&dir.path().join("a"), "1", &args, None);
    let parallel = cli(&dir.path().join("b"), "8", &args, None);
    assert!(serial.status.success() && parallel.status.success());
    assert_eq!(serial.stdout, parallel.stdout);
    let view: Value = serde_json::from_slice(&parallel.stdout).unwrap();
    assert_eq!(view["total_records"], 200);
    // Without a search every file is a record and keeps its original.
    let all = ["query", "--repo", root, "--count"];
    let serial = ok(cli(&dir.path().join("c"), "1", &all, None));
    let parallel = ok(cli(&dir.path().join("d"), "8", &all, None));
    assert_eq!(serial["artifact"], parallel["artifact"]);
    assert_eq!(blobs(&dir.path().join("d")), 2000);
}

#[test]
fn only_matching_files_keep_their_original_and_recovery_reads_the_rest_locally() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    repo(&root, 50);
    let cache = dir.path().join("cache");
    let view = ok(cli(
        &cache,
        "4",
        &[
            "query",
            "--repo",
            root.to_str().unwrap(),
            "--find",
            "needle",
        ],
        None,
    ));
    assert_eq!(view["total_records"], 5);
    assert_eq!(blobs(&cache), 5);
    let artifact = view["artifact"].as_str().unwrap();
    let manifest = ok(cli(&cache, "4", &["expand", artifact, "--manifest"], None));
    assert_eq!(manifest["total_snapshots"], 50);

    // An unmatched file is searched through its unchanged local copy.
    let found = ok(cli(
        &cache,
        "4",
        &["expand", artifact, "--find", "hay only 7"],
        None,
    ));
    assert_eq!(found["total_records"], 1);
    // Its original was never stored, so the result keeps its own copy and
    // expands after the local file changes.
    let kept = found["artifact"].as_str().unwrap().to_owned();
    std::fs::write(root.join("d0/f0007.txt"), "rewritten\n").unwrap();
    let again = ok(cli(&cache, "4", &["expand", &kept], None));
    assert!(again.to_string().contains("hay only 7"), "{again}");
    std::fs::write(root.join("d0/f0007.txt"), "file 7\nhay only 7\n").unwrap();
    // Once it changes, it is counted as not retained instead.
    std::fs::write(root.join("d0/f0007.txt"), "rewritten\n").unwrap();
    let found = ok(cli(
        &cache,
        "4",
        &["expand", artifact, "--find", "hay only 7"],
        None,
    ));
    assert_eq!(found["total_records"], 0);
    assert_eq!(found["scan_complete"], false);
    let searched = found["artifact"].as_str().unwrap();
    let manifest = ok(cli(&cache, "4", &["expand", searched, "--manifest"], None));
    assert_eq!(
        manifest["skipped"]["snapshot_not_retained"], 1,
        "{manifest}"
    );
}

#[test]
fn reusing_a_scan_checks_the_files_its_records_came_from() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    repo(&root, 30);
    let cache = dir.path().join("cache");
    let root_arg = root.to_str().unwrap();
    let search = ok(cli(
        &cache,
        "4",
        &["query", "--repo", root_arg, "--find", "needle"],
        None,
    ));
    let count = ok(cli(
        &cache,
        "4",
        &["query", "--repo", root_arg, "--find", "needle", "--count"],
        None,
    ));
    let reuse = |artifact: &Value| {
        let spec = json!({"version": 1, "source": {"type": "artifact", "id": artifact}});
        cli(
            &cache,
            "4",
            &["query", "--spec", "-"],
            Some(&spec.to_string()),
        )
    };

    // A file that contributed nothing changed: noted, not fatal.
    std::fs::write(root.join("d1/f0001.txt"), "now with a needle\n").unwrap();
    let view = ok(reuse(&search["artifact"]));
    assert_eq!(view["total_records"], 3);
    let manifest = ok(cli(
        &cache,
        "4",
        &["expand", view["artifact"].as_str().unwrap(), "--manifest"],
        None,
    ));
    assert_eq!(manifest["skipped"]["changed_since_scan"], 1, "{manifest}");
    // A computed count depends on every file.
    let output = reuse(&count["artifact"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("source changed"));

    // A file a record came from changed: the reuse is rejected.
    std::fs::write(root.join("d0/f0000.txt"), "gone\n").unwrap();
    let output = reuse(&search["artifact"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("source changed"));
}

/// A reason a scan is incomplete is said once, however many files it covers:
/// twenty unreadable files once filled the sixteen-note cap with copies of
/// one sentence and pushed out the notes that came after it.
#[cfg(unix)]
#[test]
fn an_incomplete_scan_says_each_reason_once() {
    use std::os::unix::fs::PermissionsExt;
    // Later reasons are still recorded after one that repeats.
    let mut data = scopelet::model::Dataset::default();
    for _ in 0..40 {
        data.incomplete("some files unreadable or over 32 MiB".into());
    }
    data.incomplete("scan interrupted".into());
    assert_eq!(
        data.notes,
        ["some files unreadable or over 32 MiB", "scan interrupted"]
    );
    assert!(!data.scan_complete);

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    repo(&root, 40);
    let locked: Vec<_> = (0..20)
        .map(|i| root.join(format!("d{}/f{i:04}.txt", i % 7)))
        .collect();
    for path in &locked {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o000)).unwrap();
    }
    let view = cli(
        &dir.path().join("cache"),
        "4",
        &["query", "--repo", root.to_str().unwrap(), "--count"],
        None,
    );
    for path in &locked {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644)).unwrap();
    }
    let view = ok(view);
    let manifest = ok(cli(
        &dir.path().join("cache"),
        "4",
        &["expand", view["artifact"].as_str().unwrap(), "--manifest"],
        None,
    ));
    if manifest["skipped"]["unreadable_or_oversize"] != 20 {
        // Root reads a mode-000 file: nothing here is unreadable to it.
        assert_eq!(view["scan_complete"], true, "{view}");
        return;
    }
    assert_eq!(view["scan_complete"], false, "{view}");
    let notes: Vec<&str> = manifest["notes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n.as_str().unwrap())
        .collect();
    let unreadable = notes.iter().filter(|n| n.contains("unreadable")).count();
    assert_eq!(unreadable, 1, "{notes:?}");
}

/// A scan reads 128 MiB at most: it stops before the file that would take
/// it past the cap. It once stopped after it, up to 32 MiB too late.
#[test]
fn a_scan_stops_before_the_file_that_would_exceed_its_byte_cap() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    std::fs::create_dir_all(&root).unwrap();
    // Five sparse files of 30 MiB: four fit in 128 MiB, the fifth does not.
    for i in 0..5 {
        let file = std::fs::File::create(root.join(format!("big{i}.bin"))).unwrap();
        file.set_len(30 * 1024 * 1024).unwrap();
    }
    std::fs::write(root.join("z-last.txt"), "after the cap\n").unwrap();
    let view = ok(cli(
        &dir.path().join("cache"),
        "4",
        &["query", "--repo", root.to_str().unwrap(), "--count"],
        None,
    ));
    assert_eq!(view["scan_complete"], false, "{view}");
    let manifest = ok(cli(
        &dir.path().join("cache"),
        "4",
        &["expand", view["artifact"].as_str().unwrap(), "--manifest"],
        None,
    ));
    assert_eq!(manifest["skipped"]["binary_or_non_utf8"], 4, "{manifest}");
    assert!(
        manifest["notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n.as_str().unwrap().contains("scan stopped at")),
        "{manifest}"
    );
}

/// An include glob picks files of the scope: what the scope leaves out stays
/// out, as every view of a repository says.
#[test]
fn include_globs_do_not_admit_hidden_or_ignored_files() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    for folder in ["target", ".github", "src/deep"] {
        std::fs::create_dir_all(root.join(folder)).unwrap();
    }
    std::fs::write(root.join(".gitignore"), "ignored.rs\ntarget/\n").unwrap();
    for file in [
        "ignored.rs",
        ".env",
        ".hidden.rs",
        "target/x.rs",
        ".github/a.yml",
        "shown.rs",
        "src/a.rs",
        "src/deep/b.rs",
        "src/c.md",
    ] {
        std::fs::write(root.join(file), "needle\n").unwrap();
    }
    let sources = |globs: &[&str]| -> Vec<String> {
        let mut args = vec![
            "query",
            "--repo",
            root.to_str().unwrap(),
            "--find",
            "needle",
        ];
        args.extend(globs);
        let view = ok(cli(&dir.path().join("cache"), "1", &args, None));
        assert_eq!(view["scan_complete"], true);
        view["records"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["source"].as_str().unwrap().to_owned())
            .collect()
    };
    let all = ["shown.rs", "src/a.rs", "src/c.md", "src/deep/b.rs"];
    assert_eq!(sources(&[]), all);
    assert_eq!(sources(&["--include", "**"]), all);
    let rust = ["shown.rs", "src/a.rs", "src/deep/b.rs"];
    assert_eq!(sources(&["--include", "*.rs"]), rust);
    assert_eq!(sources(&["--include", "src/**"]), all[1..]);
    assert_eq!(
        sources(&[
            "--include",
            "*.rs",
            "--include",
            "*.md",
            "--exclude",
            "src/deep"
        ]),
        all[..3]
    );
    assert!(sources(&["--include", ".env"]).is_empty());
}

/// `!.env.example` tells git to track a hidden file. It is no less hidden.
#[test]
fn a_hidden_file_an_ignore_rule_takes_back_stays_out() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join(".hidden-root");
    std::fs::create_dir_all(root.join(".config")).unwrap();
    std::fs::write(
        root.join(".gitignore"),
        ".env*\n!.env.example\n!.config/\n*.log\n!kept.log\n",
    )
    .unwrap();
    for name in [
        ".env.example",
        ".config/a.txt",
        "a.txt",
        "kept.log",
        "x.log",
    ] {
        std::fs::write(root.join(name), "needle\n").unwrap();
    }
    let found = |include: &[&str]| -> Vec<String> {
        let args = ["query", "--find", "needle", "--repo"];
        let args = [&args[..], &[root.to_str().unwrap()], include].concat();
        let view = ok(cli(&dir.path().join("cache"), "1", &args, None));
        let records = view["records"].as_array().unwrap().iter();
        records
            .map(|r| r["source"].as_str().unwrap().to_owned())
            .collect()
    };
    assert_eq!(found(&[]), ["a.txt", "kept.log"]);
    assert_eq!(found(&["--include", "**"]), ["a.txt", "kept.log"]);
    assert!(found(&["--include", ".env*"]).is_empty());
}

/// A glob that begins with `#` is no comment, and an empty one is refused:
/// either once selected every file.
#[test]
fn an_include_glob_never_selects_what_it_does_not_name() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    std::fs::create_dir_all(&root).unwrap();
    for name in ["#server.py#", "server.py"] {
        std::fs::write(root.join(name), "needle\n").unwrap();
    }
    let query = |include: &str| {
        let root = root.to_str().unwrap();
        let args = ["query", "--repo", root, "--include", include];
        cli(&dir.path().join("cache"), "1", &args, None)
    };
    for include in ["#*.py#", "\\#*.py#"] {
        let view = ok(query(include));
        assert_eq!(view["total_records"], 1, "{include}: {view}");
        assert_eq!(view["records"][0]["source"], "#server.py#");
    }
    assert!(!query(" ").status.success());
}

/// A file that changed since the scan is counted once, however often the
/// artifact is queried again.
#[test]
fn a_changed_file_is_counted_once_over_several_reuses() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("a.txt"), "needle\n").unwrap();
    std::fs::write(root.join("b.txt"), "hay\n").unwrap();
    let cache = dir.path().join("cache");
    let args = [
        "query",
        "--find",
        "needle",
        "--repo",
        root.to_str().unwrap(),
    ];
    let mut view = ok(cli(&cache, "1", &args, None));
    std::fs::write(root.join("b.txt"), "more hay\n").unwrap();
    for round in 0..3 {
        let spec =
            json!({"version":1,"source":{"type":"artifact","id":view["artifact"]},"operations":[]});
        view = ok(cli(
            &cache,
            "1",
            &["query", "--spec", "-"],
            Some(&spec.to_string()),
        ));
        let id = view["artifact"].as_str().unwrap();
        let manifest = ok(cli(&cache, "1", &["expand", id, "--manifest"], None));
        assert_eq!(manifest["skipped"]["changed_since_scan"], 1, "{round}");
        let notes = manifest["notes"].as_array().unwrap().iter();
        let said = notes.filter(|n| n.as_str().unwrap().contains("changed since the scan"));
        assert_eq!(said.count(), 1, "{round}: {manifest}");
    }
}
