//! Query shortcuts: group order, --top, --unique, --include/--exclude,
//! --regex/--ignore-case, and flags that would be silently ignored.
use serde_json::{Value, json};

fn cli(dir: &std::path::Path, args: &[&str]) -> std::process::Output {
    assert_cmd::Command::new(assert_cmd::cargo::cargo_bin!("scopelet"))
        .arg("--cache-dir")
        .arg(dir.join("cache"))
        .args(args)
        .output()
        .unwrap()
}

fn ok(output: std::process::Output) -> Value {
    assert!(output.status.success(), "{output:?}");
    serde_json::from_slice(&output.stdout).unwrap()
}

fn rejected(output: std::process::Output, hint: &str) {
    assert!(!output.status.success(), "accepted: {output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains(hint), "{hint:?} not in {stderr}");
}

/// Events whose suites occur 1, 3 and 2 times, in that key order.
fn events(dir: &std::path::Path) -> String {
    let path = dir.join("events.jsonl");
    let rows: Vec<String> = ["a", "b", "b", "c", "b", "c"]
        .iter()
        .map(|suite| json!({"suite": suite, "status": "failed"}).to_string())
        .collect();
    std::fs::write(&path, rows.join("\n")).unwrap();
    path.to_string_lossy().into_owned()
}

fn keys(view: &Value) -> Vec<(String, u64)> {
    view["records"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            (
                r["value"]["key"].as_str().unwrap().to_owned(),
                r["value"]["count"].as_u64().unwrap(),
            )
        })
        .collect()
}

#[test]
fn the_group_shortcut_lists_the_largest_groups_first() {
    let dir = tempfile::tempdir().unwrap();
    let file = events(dir.path());
    let pairs = |v: &[(&str, u64)]| -> Vec<(String, u64)> {
        v.iter().map(|(k, n)| (k.to_string(), *n)).collect()
    };
    // Streamed JSONL aggregation and the materialized pipeline agree.
    for format in [&["--format", "jsonl"][..], &["--format", "json"][..]] {
        let path = if format[1] == "json" {
            let json = dir.path().join("events.json");
            let rows: Vec<Value> = std::fs::read_to_string(&file)
                .unwrap()
                .lines()
                .map(|l| serde_json::from_str(l).unwrap())
                .collect();
            std::fs::write(&json, Value::Array(rows).to_string()).unwrap();
            json.to_string_lossy().into_owned()
        } else {
            file.clone()
        };
        let mut args = vec!["query", "--file", &path];
        args.extend_from_slice(format);
        args.extend_from_slice(&["--group", "/suite"]);
        let view = ok(cli(dir.path(), &args));
        assert_eq!(keys(&view), pairs(&[("b", 3), ("c", 2), ("a", 1)]));
    }
    // A spec keeps key order unless it asks for counts.
    for (order, expected) in [
        (None, pairs(&[("a", 1), ("b", 3), ("c", 2)])),
        (Some("count"), pairs(&[("b", 3), ("c", 2), ("a", 1)])),
        (Some("key"), pairs(&[("a", 1), ("b", 3), ("c", 2)])),
    ] {
        let mut group = json!({"op": "group", "pointer": "/suite"});
        if let Some(order) = order {
            group["order"] = json!(order);
        }
        let spec = dir.path().join("spec.json");
        let request = json!({"version": 1, "source": {"type": "file", "path": file, "format": "jsonl"}, "operations": [group]});
        std::fs::write(&spec, request.to_string()).unwrap();
        let view = ok(cli(
            dir.path(),
            &["query", "--spec", spec.to_str().unwrap()],
        ));
        assert_eq!(keys(&view), expected, "{order:?}");
    }
}

#[test]
fn top_limits_the_view_while_the_artifact_keeps_every_record() {
    let dir = tempfile::tempdir().unwrap();
    let file = events(dir.path());
    let view = ok(cli(
        dir.path(),
        &[
            "query", "--file", &file, "--format", "jsonl", "--group", "/suite", "--top", "1",
        ],
    ));
    assert_eq!(keys(&view), vec![("b".to_owned(), 3)]);
    assert_eq!(view["total_records"], 3);
    assert_eq!(view["omitted_records"], 2);
    assert_eq!(view["next_offset"], 1);
    assert_eq!(view["display_complete"], false);
    let artifact = view["artifact"].as_str().unwrap();
    let all = ok(cli(dir.path(), &["expand", artifact]));
    assert_eq!(all["total_records"], 3);
    // A limit at or above the result changes nothing.
    let whole = ok(cli(
        dir.path(),
        &[
            "query", "--file", &file, "--format", "jsonl", "--group", "/suite", "--top", "9",
        ],
    ));
    assert_eq!(whole["display_complete"], true);
    assert_eq!(whole["artifact"], artifact);
}

#[test]
fn project_then_group_uses_the_projected_key() {
    let dir = tempfile::tempdir().unwrap();
    let file = events(dir.path());
    let view = ok(cli(
        dir.path(),
        &[
            "query",
            "--file",
            &file,
            "--format",
            "jsonl",
            "--project",
            "/suite",
            "--group",
            "/suite",
        ],
    ));
    assert_eq!(keys(&view)[0], ("b".to_owned(), 3));
}

/// After `project`, records are keyed by the pointers themselves: a filter
/// on a projected pointer must find that key, as `group` does, instead of
/// silently matching nothing.
#[test]
fn project_then_filter_uses_the_projected_key() {
    let dir = tempfile::tempdir().unwrap();
    let file = events(dir.path());
    let spec = dir.path().join("spec.json");
    let count = |equals: Value| -> Value {
        let request = json!({"version": 1,
            "source": {"type": "file", "path": file, "format": "jsonl"},
            "operations": [
                {"op": "project", "pointers": ["/suite"]},
                {"op": "filter", "pointer": "/suite", "equals": equals},
                {"op": "count"}]});
        std::fs::write(&spec, request.to_string()).unwrap();
        ok(cli(
            dir.path(),
            &["query", "--spec", spec.to_str().unwrap()],
        ))["records"][0]["value"]["count"]
            .clone()
    };
    assert_eq!(count(json!("b")), 3);
    assert_eq!(count(json!("a")), 1);
    assert_eq!(count(json!("absent")), 0);
    // A missing key still differs from an explicit null.
    assert_eq!(count(Value::Null), 0);
}

#[test]
fn unique_include_exclude_regex_and_ignore_case_shortcuts() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(repo.join("src/a.rs"), "fn main() { Panic!(\"x\") }\n").unwrap();
    std::fs::write(repo.join("src/b.txt"), "panicked here\n").unwrap();
    std::fs::write(repo.join("notes.md"), "PANIC in notes\n").unwrap();
    let repo = repo.to_str().unwrap();
    let count = |args: &[&str]| -> u64 {
        let mut all = vec!["query", "--repo", repo];
        all.extend_from_slice(args);
        all.push("--count");
        ok(cli(dir.path(), &all))["records"][0]["value"]["count"]
            .as_u64()
            .unwrap()
    };
    assert_eq!(count(&["--find", "panic"]), 1);
    assert_eq!(count(&["--find", "panic", "--ignore-case"]), 3);
    assert_eq!(count(&["--find", "^panic", "--regex", "--ignore-case"]), 2);
    assert_eq!(
        count(&["--find", "panic", "--ignore-case", "--include", "src/**"]),
        2
    );
    assert_eq!(
        count(&["--find", "panic", "--ignore-case", "--exclude", "*.md"]),
        2
    );

    let file = events(dir.path());
    let view = ok(cli(
        dir.path(),
        &[
            "query",
            "--file",
            &file,
            "--format",
            "jsonl",
            "--project",
            "/suite",
            "--unique",
        ],
    ));
    assert_eq!(view["total_records"], 3);
}

#[test]
fn flags_that_would_be_ignored_are_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let file = events(dir.path());
    rejected(
        cli(
            dir.path(),
            &["query", "--repo", ".", "--format", "json", "--find", "x"],
        ),
        "--file",
    );
    rejected(
        cli(dir.path(), &["query", "--repo", ".", "--context", "2"]),
        "--find",
    );
    rejected(
        cli(dir.path(), &["query", "--repo", ".", "--regex"]),
        "--find",
    );
    rejected(
        cli(
            dir.path(),
            &[
                "query", "--file", &file, "--output", "compact", "--mode", "ultra",
            ],
        ),
        "--mode applies to JSON output",
    );
    rejected(
        cli(
            dir.path(),
            &[
                "query", "--file", &file, "--output", "compact", "--top", "2",
            ],
        ),
        "--top applies to JSON output",
    );
    rejected(
        cli(dir.path(), &["query", "--file", &file, "--include", "*.rs"]),
        "cannot be used with",
    );
    rejected(
        cli(dir.path(), &["query", "--file", &file, "--top", "0"]),
        "--top must be at least 1",
    );
}

#[test]
fn a_filter_compares_numbers_by_value_at_any_size() {
    let dir = tempfile::tempdir().unwrap();
    let values = [
        "1",
        "1.0",
        "1e0",
        "10E-1",
        "2",
        "\"1\"",
        "true",
        "null",
        "0",
        "-0",
        "0.00",
        "-1",
        "100",
        "1e+2",
        "0.1",
        "0.10000000000000001",
        // Neighbours that a 64-bit float reads as one number.
        "9007199254740992",
        "9007199254740993",
        "9007199254740993.0",
        "1e999999999999999999999",
        "[1.0,{\"a\":2}]",
        "{\"a\":[1.0],\"b\":2}",
    ];
    let rows = |separator: &str| {
        let rows: Vec<_> = values.iter().map(|v| format!("{{\"v\":{v}}}")).collect();
        rows.join(separator)
    };
    // JSONL is counted as a stream, a JSON array through the pipeline.
    std::fs::write(dir.path().join("a.jsonl"), rows("\n")).unwrap();
    std::fs::write(dir.path().join("a.json"), format!("[{}]", rows(","))).unwrap();
    for (equals, expected) in [
        ("1", 4),
        ("1.0", 4),
        ("0", 3),
        ("-0.0", 3),
        ("-1.0", 1),
        ("100", 2),
        ("0.1", 1),
        ("0.10000000000000001", 1),
        ("9007199254740992", 1),
        ("9007199254740993", 2),
        ("1e999999999999999999999", 1),
        ("1e999999999999999999998", 0),
        ("\"1\"", 1),
        ("true", 1),
        ("null", 1),
        ("[1,{\"a\":2.0}]", 1),
        ("{\"b\":2.0,\"a\":[1]}", 1),
        ("{\"a\":[1]}", 0),
    ] {
        for format in ["jsonl", "json"] {
            let file = dir.path().join(format!("a.{format}"));
            let args = [
                "query",
                "--file",
                file.to_str().unwrap(),
                "--format",
                format,
            ];
            let args = [
                &args[..],
                &["--filter", "/v", "--equals", equals, "--count"],
            ]
            .concat();
            let output = cli(dir.path(), &args);
            assert!(output.status.success(), "{output:?}");
            let view: Value = serde_json::from_slice(&output.stdout).unwrap();
            let count = &view["records"][0]["value"]["count"];
            assert_eq!(count, expected, "--equals {equals} in {format}");
        }
    }
}

/// What `query --spec` answers for a saved artifact and these operations.
fn reuse(dir: &std::path::Path, artifact: &Value, operations: Value) -> std::process::Output {
    let spec = dir.join("spec.json");
    let source = json!({"type": "artifact", "id": artifact});
    let request = json!({"version": 1, "source": source, "operations": operations});
    std::fs::write(&spec, request.to_string()).unwrap();
    cli(dir, &["query", "--spec", spec.to_str().unwrap()])
}

/// A `null` of a JSON source is a value: saved, it is not a record without one.
#[test]
fn a_saved_null_is_still_a_json_value() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a.json");
    std::fs::write(&file, "[null,1]").unwrap();
    let args = ["query", "--file", file.to_str().unwrap(), "--format"];
    let view = ok(cli(dir.path(), &[&args[..], &["json"]].concat()));
    assert_eq!(view["records"][0].get("value"), Some(&Value::Null));

    let id = view["artifact"].as_str().unwrap();
    let saved = ok(cli(dir.path(), &["expand", id]));
    assert_eq!(saved["records"], view["records"]);
    let filter = json!([{"op": "filter", "pointer": "", "equals": 1}]);
    let one = ok(reuse(dir.path(), &view["artifact"], filter));
    assert_eq!(one["total_records"], 1, "{one}");

    // A record of text still has none.
    let text = ok(cli(dir.path(), &[&args[..], &["text"]].concat()));
    let text = ok(cli(
        dir.path(),
        &["expand", text["artifact"].as_str().unwrap()],
    ));
    assert_eq!(text["records"][0].get("value"), None);
}

/// "None" is an answer about the file too: it is not given again once the file
/// has changed.
#[test]
fn a_saved_empty_answer_is_not_reused_for_a_changed_file() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("runs.jsonl");
    for operations in [
        &["--filter", "/status", "--equals", "\"failed\""][..],
        &[
            "--filter",
            "/status",
            "--equals",
            "\"failed\"",
            "--group",
            "/suite",
        ],
    ] {
        std::fs::write(&file, "{\"suite\":\"a\",\"status\":\"ok\"}\n").unwrap();
        let args = [
            "query",
            "--file",
            file.to_str().unwrap(),
            "--format",
            "jsonl",
        ];
        let view = ok(cli(dir.path(), &[&args[..], operations].concat()));
        assert_eq!(view["total_records"], 0);
        let same = ok(reuse(dir.path(), &view["artifact"], json!([])));
        assert_eq!(same["total_records"], 0);

        std::fs::write(&file, "{\"suite\":\"a\",\"status\":\"failed\"}\n").unwrap();
        rejected(
            reuse(dir.path(), &view["artifact"], json!([])),
            "source changed",
        );
    }
}

/// A pattern reads the whole text: `\A` is its beginning, not each line's, and
/// blank lines are found together.
#[test]
fn a_regex_finds_the_lines_it_matches_in_the_whole_text() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("log");
    let lines = |text: &str, pattern: &str| -> Vec<(u64, u64)> {
        std::fs::write(&path, text).unwrap();
        let view = ok(cli(
            dir.path(),
            &[
                "query",
                "--file",
                path.to_str().unwrap(),
                "--regex",
                "--find",
                pattern,
                "--context",
                "0",
                "--max-bytes",
                "1048576",
            ],
        ));
        let line = |r: &Value, key: &str| r[key].as_u64().unwrap();
        let records = view["records"].as_array().unwrap();
        records
            .iter()
            .map(|r| (line(r, "start_line"), line(r, "end_line")))
            .collect()
    };
    let text = "foo\ngap\n\n\ngap\nfoo\n";
    assert_eq!(lines(text, r"\Afoo|^\n\n"), [(1, 1), (3, 4)]);
    assert_eq!(lines(text, r"\Afoo"), [(1, 1)]);
    assert_eq!(lines("x\nx", r"x\z"), [(2, 2)]);
    assert_eq!(lines(text, "^foo$"), [(1, 1), (6, 6)]);
    assert_eq!(lines(text, r"^\s*$"), [(3, 4)]);
    assert_eq!(lines(text, "^$"), [(3, 4)]);
    assert_eq!(lines("a\r\n\r\nb\r\n", "^$"), [(2, 2)]);
    assert_eq!(lines("a\nb", "x*"), [(1, 2)]);
    // A match that starts on the line another one ends on is found as well.
    assert_eq!(lines("ERROR\n\nnext\n", r"ERROR|\n\n"), [(1, 2)]);
    assert_eq!(lines("a\n\n\n\n\nb\n", r"\n\n\n"), [(1, 5)]);
    // Blank lines matched together are not matched again from each of them.
    let blank = "\n".repeat(200_000);
    let started = std::time::Instant::now();
    assert_eq!(lines(&blank, r"^\s*$"), [(1, 200_000)]);
    assert!(started.elapsed().as_secs() < 20, "{:?}", started.elapsed());
}

#[test]
fn operations_without_parameters_reject_unknown_ones() {
    let dir = tempfile::tempdir().unwrap();
    let file = events(dir.path());
    for (operation, valid) in [
        (json!({"op":"count"}), true),
        (json!({"op":"unique"}), true),
        (json!({"op":"count","equals":0}), false),
        (json!({"op":"unique","pointer":"/suite"}), false),
    ] {
        let spec = dir.path().join("spec.json");
        let request = json!({"version":1,"source":{"type":"file","path":file,"format":"jsonl"},"operations":[operation]});
        std::fs::write(&spec, request.to_string()).unwrap();
        let output = cli(dir.path(), &["query", "--spec", spec.to_str().unwrap()]);
        assert_eq!(output.status.success(), valid, "{operation}: {output:?}");
    }
}

/// Colours change nothing to where a text begins, nor to what a match spans.
#[test]
fn a_coloured_text_is_searched_as_a_whole() {
    let dir = tempfile::tempdir().unwrap();
    let store = scopelet::store::Store::open(Some(dir.path().join("cache"))).unwrap();
    let text = "ready\n\x1b[31mwarn\x1b[0ming\nready\n\n\x1b[2m\x1b[0m\nend\n";
    let blob = store.put("blob", text.as_bytes()).unwrap();
    let found = |pattern: &str| -> Vec<(u64, u64)> {
        let args = ["expand", &blob, "--regex", "--context", "0", "--find"];
        let view = ok(cli(dir.path(), &[&args[..], &[pattern]].concat()));
        let line = |r: &Value, key: &str| r[key].as_u64().unwrap();
        let records = view["records"].as_array().unwrap();
        records
            .iter()
            .map(|r| (line(r, "start_line"), line(r, "end_line")))
            .collect()
    };
    assert_eq!(found(r"\Aready"), [(1, 1)]);
    assert_eq!(found(r"\Awarning"), []);
    assert_eq!(found("^warning$"), [(2, 2)]);
    assert_eq!(found(r"^\n\n"), [(4, 5)]);
}

/// The first of many records is shown whenever the answer that shows it fits.
#[test]
fn a_top_record_is_blocked_only_when_it_does_not_fit() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rows.jsonl");
    std::fs::write(
        &path,
        format!("{{\"text\":\"{}\"}}\n{{}}\n", "7".repeat(900)),
    )
    .unwrap();
    let top = |budget: usize| {
        let budget = budget.to_string();
        let args = ["query", "--format", "jsonl", "--top", "1", "--max-bytes"];
        let file = ["--file", path.to_str().unwrap()];
        cli(dir.path(), &[&args[..], &[&budget], &file].concat())
    };
    let whole = top(8192);
    let size = whole.stdout.len();
    assert_eq!(ok(whole)["shown_records"], 1);
    let exact = top(size);
    assert_eq!(exact.stdout.len(), size);
    assert_eq!(ok(exact)["shown_records"], 1);
    let short = ok(top(size - 1));
    assert_eq!(short["shown_records"], 0);
    assert_eq!(short["blocked_record"], 0);
}
