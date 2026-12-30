//! Recovery ergonomics: references as people type them, regex and
//! case-insensitive search of originals, and blobs paged by lines.
use scopelet::{compress, store::Store};
use serde_json::Value;

fn cli(cache: &std::path::Path, args: &[&str]) -> std::process::Output {
    assert_cmd::Command::new(assert_cmd::cargo::cargo_bin!("scopelet"))
        .arg("--cache-dir")
        .arg(cache)
        .args(args)
        .output()
        .unwrap()
}

fn json(output: &std::process::Output) -> Value {
    assert!(output.status.success(), "{output:?}");
    serde_json::from_slice(&output.stdout).unwrap()
}

/// The view of `raw` and the 12 hex characters its header shows.
fn view(cache: &std::path::Path, raw: &str) -> (String, String) {
    let output = compress::automatic_decision(raw.as_bytes(), Some(cache.into()), None, Some(4096))
        .map(|(view, _)| view)
        .unwrap();
    let text = String::from_utf8(output.into_owned()).unwrap();
    let id = text
        .strip_prefix("[scopelet v5 ")
        .and_then(|rest| rest.get(..12))
        .expect("view header")
        .to_owned();
    (text, id)
}

/// The full artifact reference of the view of `raw`.
fn compressed(cache: &std::path::Path, raw: &str) -> String {
    let (_, id) = view(cache, raw);
    Store::open(Some(cache.into()))
        .unwrap()
        .resolve(&id)
        .unwrap()
}

fn log(lines: usize) -> String {
    (0..lines)
        .map(|i| format!("line {i:05} worker processed the item\n"))
        .chain(std::iter::once(
            "thread 'main' PANICKED at src/lib.rs:4:2\n".into(),
        ))
        .collect()
}

#[test]
fn references_resolve_from_hashes_prefixes_and_last() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(Some(dir.path().into())).unwrap();
    let error = format!("{:#}", store.resolve("last").unwrap_err());
    assert!(error.contains("no automatic compression"), "{error}");

    let artifact = compressed(dir.path(), &log(500));
    let hash = &artifact["artifact:".len()..];
    assert_eq!(store.resolve(&artifact).unwrap(), artifact);
    assert_eq!(store.resolve(hash).unwrap(), artifact);
    assert_eq!(
        store.resolve(&hash[..8].to_ascii_uppercase()).unwrap(),
        artifact
    );
    assert_eq!(store.resolve(" last\n").unwrap(), artifact);
    // Capitals name the same item, in a full reference as in a prefix: the
    // store is addressed in lowercase whatever was typed.
    let capitals = hash.to_ascii_uppercase();
    assert_eq!(store.resolve(&capitals).unwrap(), artifact);
    assert_eq!(
        store.resolve(&format!("artifact:{capitals}")).unwrap(),
        artifact
    );
    let manifest = cli(
        dir.path(),
        &["expand", &format!("artifact:{capitals}"), "--manifest"],
    );
    assert!(manifest.status.success(), "{manifest:?}");

    // A full hash names one item even when a blob has the same bytes.
    let twin = store.put("blob", &store.get(&artifact).unwrap()).unwrap();
    assert_eq!(twin, format!("blob:{hash}"));
    assert_eq!(store.resolve(hash).unwrap(), artifact);
    let error = format!("{:#}", store.resolve(&hash[..8]).unwrap_err());
    assert!(error.contains("matches 2 cached items"), "{error}");
    // A typed prefix, as the event journal records one, names its kind.
    assert_eq!(
        store.resolve(&format!("blob:{}", &hash[..12])).unwrap(),
        twin
    );
    assert_eq!(
        store.resolve(&format!("artifact:{}", &hash[..12])).unwrap(),
        artifact
    );
    let raw = cli(
        dir.path(),
        &["expand", &format!("blob:{}", &hash[..12]), "--raw"],
    );
    assert!(raw.status.success(), "{raw:?}");
    assert_eq!(raw.stdout, store.get(&twin).unwrap());

    for bad in [
        "abc",
        "zzzzzzzzzz",
        "artifact:short",
        "blob:0123",
        "other:0123456789ab",
    ] {
        assert!(store.resolve(bad).is_err(), "{bad}");
    }
    assert!(store.resolve("00000000").is_err());

    // The latest automatic compression replaces `last`.
    let newer = compressed(dir.path(), &log(600));
    assert_eq!(store.resolve("last").unwrap(), newer);
}

/// A header shows 12 hex characters of its artifact: `expand` resolves them
/// as a prefix, as it does the 16 that views before 1.0 showed, and fails
/// loudly when two cached items share them instead of picking one.
#[test]
fn a_short_id_resolves_and_an_ambiguous_one_fails() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(Some(dir.path().into())).unwrap();
    let (_, id) = view(dir.path(), &log(500));
    let id = id.as_str();
    let artifact = store.resolve(id).unwrap();
    assert_eq!(&artifact["artifact:".len().."artifact:".len() + 12], id);
    let found = json(&cli(dir.path(), &["expand", id, "--find", "PANICKED"]));
    assert_eq!(found["total_records"], 1);
    let older = &artifact["artifact:".len().."artifact:".len() + 16];
    assert_eq!(store.resolve(older).unwrap(), artifact);

    // Another cached item whose name starts with the same 12 characters.
    let twin = format!("{id}{}", "f".repeat(52));
    std::fs::write(dir.path().join("artifacts").join(&twin), b"{}").unwrap();
    let error = format!("{:#}", store.resolve(id).unwrap_err());
    assert!(error.contains("matches 2 cached items"), "{error}");
    let output = cli(dir.path(), &["expand", id, "--manifest"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("give more characters"));
}

#[test]
fn expand_finds_text_as_the_view_shows_it() {
    let dir = tempfile::tempdir().unwrap();
    // Colours sit between the words the view shows side by side.
    let mut raw = log(500);
    let line = "\u{1b}[31mFAILED\u{1b}[0m tests/a.py::\u{1b}[1mtest_x\u{1b}[0m\n";
    raw.push_str(line);
    raw.push_str(&log(500));
    compressed(dir.path(), &raw);
    for find in [
        &["FAILED tests/a.py::test_x"][..],
        &["^FAILED tests/a.py::test_x$", "--regex"],
        // The original's own bytes are searched as before.
        &["\u{1b}[31mFAILED"],
    ] {
        let args = ["expand", "last", "--context", "0", "--find"];
        let found = json(&cli(dir.path(), &[&args[..], find].concat()));
        assert_eq!(found["total_records"], 1, "{find:?}: {found}");
        assert_eq!(found["records"][0]["start_line"], 502, "{found}");
        // What is returned is the source line, codes included.
        assert_eq!(found["records"][0]["text"], line);
    }
}

#[test]
fn expand_finds_by_prefix_with_regex_and_ignored_case() {
    let dir = tempfile::tempdir().unwrap();
    let artifact = compressed(dir.path(), &log(500));
    let prefix = &artifact["artifact:".len().."artifact:".len() + 8];
    let found = json(&cli(
        dir.path(),
        &[
            "expand",
            prefix,
            "--find",
            r"panick(ed)? at \S+",
            "--regex",
            "--ignore-case",
            "--context",
            "0",
        ],
    ));
    assert_eq!(found["total_records"], 1);
    assert_eq!(found["records"][0]["start_line"], 501);
    // Literal by default: the same pattern finds nothing.
    let literal = json(&cli(
        dir.path(),
        &["expand", "last", "--find", r"panick(ed)?"],
    ));
    assert_eq!(literal["total_records"], 0);
    // Case matters unless asked otherwise.
    let exact = json(&cli(dir.path(), &["expand", "last", "--find", "panicked"]));
    assert_eq!(exact["total_records"], 0);
    // --regex and --ignore-case belong to --find.
    assert!(
        !cli(dir.path(), &["expand", "last", "--regex"])
            .status
            .success()
    );
}

#[test]
fn a_whole_blob_is_paged_by_lines_until_it_is_complete() {
    let dir = tempfile::tempdir().unwrap();
    let raw = log(3000);
    compressed(dir.path(), &raw);
    let manifest = json(&cli(dir.path(), &["expand", "last", "--manifest"]));
    let blob = manifest["snapshots"][0]["blob"]
        .as_str()
        .unwrap()
        .to_owned();

    let (mut text, mut start, mut pages) = (String::new(), 1u64, 0);
    loop {
        let start_arg = start.to_string();
        let page = json(&cli(
            dir.path(),
            &[
                "expand",
                &blob,
                "--start",
                &start_arg,
                "--max-bytes",
                "4096",
            ],
        ));
        assert!(page.get("blocked_record").is_none(), "{page}");
        let record = &page["records"][0];
        assert_eq!(record["start_line"], start);
        text.push_str(record["text"].as_str().unwrap());
        pages += 1;
        match page["next_start"].as_u64() {
            Some(next) => {
                assert_eq!(page["display_complete"], false);
                assert_eq!(record["end_line"].as_u64().unwrap() + 1, next);
                start = next;
            }
            None => break,
        }
    }
    assert!(pages > 5, "{pages} pages");
    assert_eq!(text, raw);

    // Without --start the first page comes back the same way.
    let first = json(&cli(dir.path(), &["expand", &blob, "--max-bytes", "4096"]));
    assert_eq!(first["records"][0]["start_line"], 1);
    assert!(first["next_start"].is_u64());

    // A small blob fits whole, with no next_start.
    let small = json(&cli(dir.path(), &["expand", &blob, "--start", "2990"]));
    assert!(small.get("next_start").is_none());
    assert_eq!(small["display_complete"], true);
}

#[test]
fn offset_with_a_line_range_is_rejected_instead_of_ignored() {
    let dir = tempfile::tempdir().unwrap();
    compressed(dir.path(), &log(500));
    let output = cli(
        dir.path(),
        &["expand", "last", "--offset", "2", "--start", "1"],
    );
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("cannot be used with"));
}

/// Total bytes of stored artifacts.
fn artifact_bytes(cache: &std::path::Path) -> u64 {
    std::fs::read_dir(cache.join("artifacts"))
        .unwrap()
        .map(|entry| entry.unwrap().metadata().unwrap())
        .filter(|meta| meta.is_file())
        .map(|meta| meta.len())
        .sum()
}

/// Paging or searching a single-line original shows that whole line as one
/// record. Its artifact names the blob instead of storing the line again, so
/// recovering a 2 MB line twice stores kilobytes, not two more copies, and
/// the artifact still expands to the exact line.
#[test]
fn recovering_a_single_line_original_stores_no_second_copy() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(Some(dir.path().into())).unwrap();
    let line = format!(
        "{{\"payload\":\"{}\",\"key\":\"k39\"}}",
        "x".repeat(2_000_000)
    );
    let blob = store.put("blob", line.as_bytes()).unwrap();
    let before = artifact_bytes(dir.path());
    let page = json(&cli(dir.path(), &["expand", &blob]));
    let found = json(&cli(dir.path(), &["expand", &blob, "--find", "k39"]));
    let stored = artifact_bytes(dir.path()) - before;
    assert!(
        stored < 64 * 1024,
        "{stored} artifact bytes for two recoveries"
    );
    for view in [page, found] {
        let artifact = view["artifact"].as_str().unwrap();
        let data = store.dataset(artifact).unwrap();
        assert_eq!(data.records.len(), 1);
        assert_eq!(data.records[0].text, line);
        assert_eq!(data.records[0].blob.as_deref(), Some(blob.as_str()));
    }
}

/// A reader copies what it was shown: a line whose overwritten error stands
/// before `␍` is found by that text, though the original holds other bytes.
#[test]
fn a_line_copied_from_a_view_with_its_rewrites_is_found() {
    let dir = tempfile::tempdir().unwrap();
    let noise = "building\n".repeat(1000);
    let line = "10%\r\u{1b}[31merror\u{1b}[0m: disk full\r50%\r100% done";
    let raw = format!("{noise}{line}\n{noise}");
    let run = |args: &[&str], stdin: &str| -> Vec<u8> {
        let output = assert_cmd::Command::new(assert_cmd::cargo::cargo_bin!("scopelet"))
            .env("SCOPELET_CONFIG_DIR", dir.path().join("config"))
            .env("SCOPELET_CACHE_DIR", dir.path().join("cache"))
            .args(args)
            .write_stdin(stdin.to_owned())
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        output.stdout
    };
    let view = String::from_utf8(run(&["compress"], &raw)).unwrap();
    let copied = "error: disk full\u{240d}100% done";
    assert!(view.contains(copied), "{view}");
    for find in [
        vec!["expand", "last", "--find", copied],
        vec!["expand", "last", "--find", "full\u{240d}1"],
        vec![
            "expand",
            "last",
            "--find",
            "FULL\u{240d}[0-9]+%",
            "--regex",
            "--ignore-case",
        ],
    ] {
        let found: serde_json::Value = serde_json::from_slice(&run(&find, "")).unwrap();
        assert_eq!(found["total_records"], 1, "{find:?}: {found}");
        assert_eq!(found["records"][0]["start_line"], 998, "{find:?}: {found}");
    }
    // What was not next to it in the view is not found there.
    let absent = ["expand", "last", "--find", "50%\u{240d}100%"];
    let found: serde_json::Value = serde_json::from_slice(&run(&absent, "")).unwrap();
    assert_eq!(found["total_records"], 0, "{found}");
}

/// Parallel sessions share one cache. `last` once named the latest view of
/// them all: a search of it answered `total_records: 0` with a complete scan
/// about another session's output.
#[test]
fn last_belongs_to_the_session_that_asks() {
    let home = tempfile::tempdir().unwrap();
    let cache = home.path().join("cache");
    let scopelet = |session: Option<(&str, &str)>, args: &[&str]| {
        let mut command = assert_cmd::Command::new(assert_cmd::cargo::cargo_bin!("scopelet"));
        command
            .env("HOME", home.path())
            .env("SCOPELET_CACHE_DIR", &cache)
            .env("SCOPELET_CONFIG_DIR", home.path().join("config"))
            .env_remove("CLAUDE_CODE_SESSION_ID")
            .env_remove("CODEX_THREAD_ID")
            .env_remove("CODEX_SESSION_ID")
            .args(args);
        if let Some((name, id)) = session {
            command.env(name, id);
        }
        command
    };
    let claude = |session: &str, tool: &str, raw: &str| {
        let event = serde_json::json!({
            "hook_event_name": "PostToolUse", "tool_name": "Bash", "session_id": session,
            "tool_input": {"command": format!("{tool} build")},
            "tool_response": {"stdout": raw, "stderr": "", "interrupted": false, "isImage": false},
        });
        let output = scopelet(None, &["hook", "claude"])
            .write_stdin(event.to_string())
            .output()
            .unwrap();
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("[scopelet v5 "),
            "{output:?}"
        );
    };
    let find = |session: Option<(&str, &str)>, extra: &[&str]| {
        let args = [&["expand", "last"][..], extra].concat();
        json(&scopelet(session, &args).output().unwrap())
    };
    let first = log(500) + "alpha marker\n";
    let second = log(700) + "beta marker\n";
    claude("s-1", "make", &first);
    claude("s-2", "ninja", &second);

    let one = Some(("CLAUDE_CODE_SESSION_ID", "s-1"));
    let two = Some(("CLAUDE_CODE_SESSION_ID", "s-2"));
    for (session, marker, program) in [
        (one, "alpha marker", "`make`"),
        (two, "beta marker", "`ninja`"),
    ] {
        let found = find(session, &["--find", marker]);
        assert_eq!(found["total_records"], 1, "{found}");
        let note = found["notes"][0].as_str().unwrap();
        assert!(note.contains(program), "{note}");
        assert!(
            note.contains(", of this session, its subagents included."),
            "{note}"
        );
        let manifest = find(session, &["--manifest"]);
        assert_eq!(manifest["notes"][0].as_str().unwrap()[..20], note[..20]);
    }
    // A session that recorded nothing, and a caller of no known session, are
    // told whose output the latest view is.
    for (session, says) in [
        (
            Some(("CLAUDE_CODE_SESSION_ID", "s-3")),
            "NOT of this session",
        ),
        (None, "of an unknown session"),
    ] {
        let found = find(session, &["--find", "alpha marker", "--max-bytes", "1024"]);
        assert_eq!(found["total_records"], 0, "{found}");
        let note = found["notes"][0].as_str().unwrap();
        assert!(note.contains(says) && note.contains("`ninja`"), "{note}");
        assert!(serde_json::to_vec(&found).unwrap().len() <= 1024, "{found}");
    }
    // So is a query that reads it, in either output.
    let spec = r#"{"version":1,"source":{"type":"artifact","id":"last"},"operations":[{"op":"search","patterns":["alpha marker"]}],"max_bytes":1024}"#;
    for output in ["json", "compact"] {
        let answer = scopelet(
            Some(("CLAUDE_CODE_SESSION_ID", "s-3")),
            &["query", "--spec", "-", "--output", output],
        )
        .write_stdin(spec)
        .output()
        .unwrap();
        let answer = String::from_utf8(answer.stdout).unwrap();
        assert!(answer.len() <= 1024, "{answer}");
        assert!(answer.contains("last = "), "{output}: {answer}");
        assert!(answer.contains("NOT of this session"), "{output}: {answer}");
        assert!(answer.contains("`ninja`"), "{output}: {answer}");
    }
    let raw = scopelet(None, &["expand", "last", "--raw"])
        .output()
        .unwrap();
    assert!(raw.stdout.starts_with(b"{\"schema_version\":2"), "{raw:?}");
    assert!(String::from_utf8_lossy(&raw.stderr).starts_with("last = "));

    // Codex names the thread in the environment of the command it wraps and
    // of the recovery that follows.
    let script = home.path().join("noise.txt");
    std::fs::write(&script, log(900) + "gamma marker\n").unwrap();
    let codex = Some(("CODEX_THREAD_ID", "t-1"));
    let run = scopelet(codex, &["run", "--auto", "--", "cat"])
        .arg(&script)
        .output()
        .unwrap();
    assert!(run.stdout.starts_with(b"[scopelet v5 "), "{run:?}");
    assert_eq!(find(codex, &["--find", "gamma marker"])["total_records"], 1);
    assert_eq!(find(one, &["--find", "alpha marker"])["total_records"], 1);
}

/// A view prints JSON compact, with sorted keys and its own spelling of
/// numbers: text copied from it is found in the original all the same.
#[test]
fn expand_finds_json_text_as_the_view_shows_it() {
    let dir = tempfile::tempdir().unwrap();
    let find = |raw: &str, text: &[&str]| {
        let store = Store::open(Some(dir.path().into())).unwrap();
        let blob = store.put("blob", raw.as_bytes()).unwrap();
        let args = [&["expand", &blob, "--context", "0", "--find"][..], text].concat();
        json(&cli(dir.path(), &args))
    };
    let row = |i: usize| format!("{{\"name\": \"svc-{i}\", \"id\": {i}, \"load\": 1e400}}");
    let lines: String = (0..200).map(|i| row(i) + "\n").collect();
    let pretty = format!(
        "[\n{}\n]\n",
        (0..200)
            .map(|i| format!("  {{\n    \"name\": \"svc-{i}\",\n    \"id\": {i}\n  }}"))
            .collect::<Vec<_>>()
            .join(",\n")
    );
    // The text comes from a real view.
    let shown = view(dir.path(), &lines).0;
    assert!(shown.contains("\"id\"") || shown.contains("id"), "{shown}");

    let found = find(&lines, &["\"id\":70,\"load\":1e+400,\"name\":\"svc-70\""]);
    assert_eq!(found["total_records"], 1, "{found}");
    assert_eq!(found["records"][0]["start_line"], 71, "{found}");
    assert_eq!(found["records"][0]["text"], row(70) + "\n");
    let found = find(&lines, &["1e+400"]);
    assert_eq!(found["records"][0]["end_line"], 200, "{found}");
    let found = find(&lines, &["\"ID\":7[01],", "--regex", "--ignore-case"]);
    assert_eq!(found["records"][0]["start_line"], 71, "{found}");
    assert_eq!(found["records"][0]["end_line"], 72, "{found}");

    let found = find(&pretty, &["\"id\":70,\"name\":\"svc-70\""]);
    assert_eq!(found["total_records"], 1, "{found}");
    assert_eq!(
        found["records"][0]["text"],
        "    \"name\": \"svc-70\",\n    \"id\": 70\n"
    );
    // A line of another JSON value may come first.
    let mixed = "null\n{\"b\": 2, \"a\": 1}\n";
    let found = find(mixed, &["\"a\":1,\"b\":2"]);
    assert_eq!(found["records"][0]["start_line"], 2, "{found}");
    // The source's own bytes come first, and nothing is found where nothing is.
    assert_eq!(find(&lines, &["\"id\": 70,"])["total_records"], 1);
    assert_eq!(find(&lines, &["\"id\":700,"])["total_records"], 0);
    assert_eq!(find("plain {\"a\": 1}\n", &["\"a\":1"])["total_records"], 0);
}

/// `--offset` pages records. A blob is paged by lines, and neither a manifest
/// nor raw bytes are paged at all: the flag was accepted and did nothing.
#[test]
fn an_offset_that_would_page_nothing_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let artifact = compressed(dir.path(), &log(500));
    let store = Store::open(Some(dir.path().into())).unwrap();
    let blob = store.references(&artifact).unwrap().remove(0);
    for args in [
        &["expand", &blob, "--offset", "2"][..],
        &["expand", &blob, "--raw", "--offset", "2"],
        &["expand", &artifact, "--manifest", "--offset", "2"],
    ] {
        let output = cli(dir.path(), args);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        let error = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(error.contains("--offset"), "{args:?}: {error}");
    }
    for args in [
        &["expand", &blob, "--offset", "0"][..],
        &["expand", &artifact, "--offset", "1"],
        &["expand", &blob, "--find", "line 0", "--offset", "1"],
    ] {
        json(&cli(dir.path(), args));
    }
}

/// What a query saved can be read back, as deep as an original may be.
#[test]
fn the_deepest_json_original_is_read_back_from_its_artifact() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("deep.json");
    let deep = format!("{}1{}", "[".repeat(126), "]".repeat(126));
    std::fs::write(&file, &deep).unwrap();
    let path = file.to_str().unwrap();
    let query = ["query", "--file", path, "--format", "json"];
    let output = cli(dir.path(), &query);
    assert!(output.status.success(), "{output:?}");
    // The view is as deep as its artifact, and `serde_json` has its limit.
    let printed = String::from_utf8(output.stdout).unwrap();
    let start = printed.find("artifact:").unwrap();
    let artifact = &printed[start..start + "artifact:".len() + 64];
    for args in [
        &["expand", artifact][..],
        &["expand", artifact, "--manifest"],
        &["expand", artifact, "--find", "1"],
    ] {
        let output = cli(dir.path(), args);
        assert!(output.status.success(), "{args:?}: {output:?}");
    }
    let output = cli(dir.path(), &["expand", artifact]);
    let printed = String::from_utf8(output.stdout).unwrap();
    let printed: String = printed.split_whitespace().collect();
    // The elements of the outer array are the records.
    let record = format!("\"value\":{}}}", &deep[1..deep.len() - 1]);
    assert!(printed.contains(&record), "{printed}");
}

/// A record that fits the budget with the notes it needs is shown, at every
/// size around the limit.
#[test]
fn a_record_is_blocked_only_when_it_does_not_fit() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(Some(dir.path().into())).unwrap();
    let mut last = (0, false);
    for length in (100..1000).step_by(20) {
        let blob = store.put("blob", "7".repeat(length).as_bytes()).unwrap();
        let output = cli(dir.path(), &["expand", &blob, "--max-bytes", "1024"]);
        assert!(output.stdout.len() <= 1024, "{}", output.stdout.len());
        let blocked = json(&output)["blocked_record"].is_number();
        assert!(!last.1 || blocked, "{length} fits, a shorter one did not");
        if !blocked {
            last.0 = output.stdout.len();
        }
        last.1 = blocked;
    }
    assert!(last.1, "nothing was blocked");
    assert!(last.0 > 1000, "blocked past {} bytes", last.0);
}
