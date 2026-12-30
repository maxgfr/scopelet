//! Compact view contracts: one header line with a 12-character artifact ID
//! and no footer, labels by line number alone for the one `input` text,
//! tables as CSV rows, cleaned display copies, cut oversized lines, folded
//! repetitions and diagnostic-first selection, with the original bytes always
//! recoverable from the store.
use scopelet::{
    commands::Profile,
    compress,
    model::{Dataset, Record},
    store::Store,
};
use serde_json::{Value, json};

/// The automatic view of `raw` at `budget`, without a profile.
fn compress(dir: &std::path::Path, raw: &[u8], budget: usize) -> String {
    let output = compress::automatic_decision(raw, Some(dir.to_path_buf()), None, Some(budget))
        .map(|(view, _)| view)
        .unwrap();
    assert!(output.len() <= budget, "{} bytes over budget", output.len());
    String::from_utf8(output.into_owned()).unwrap()
}

/// The automatic view of `raw` for `profile`, ranked by `anchors`.
fn anchored(
    dir: &std::path::Path,
    raw: &str,
    profile: Option<Profile>,
    anchors: &[&str],
) -> String {
    let anchors: Vec<String> = anchors.iter().map(|s| s.to_string()).collect();
    let output = compress::automatic_anchored(
        "cli",
        raw.as_bytes(),
        Some(dir.to_path_buf()),
        profile,
        None,
        &anchors,
    );
    String::from_utf8(output.into_owned()).unwrap()
}

/// The automatic view of a search in the smallest budget.
fn search(dir: &std::path::Path, raw: &str) -> String {
    let (output, _) = compress::automatic_decision(
        raw.as_bytes(),
        Some(dir.to_path_buf()),
        Some(Profile::Search),
        Some(1024),
    )
    .unwrap();
    assert!(output.len() <= 1024, "{} bytes over budget", output.len());
    String::from_utf8(output.into_owned()).unwrap()
}

/// The 12 hex characters a header shows.
fn short_id(text: &str) -> &str {
    text.strip_prefix("[scopelet v5 ")
        .and_then(|rest| rest.get(..12))
        .filter(|id| id.bytes().all(|b| b.is_ascii_hexdigit()))
        .unwrap_or_else(|| panic!("no view header: {text}"))
}

fn original(dir: &std::path::Path, text: &str) -> Vec<u8> {
    let store = Store::open(Some(dir.to_path_buf())).unwrap();
    let artifact = store.resolve(short_id(text)).unwrap();
    let data: Dataset = store.dataset(&artifact).unwrap();
    store.get(&data.snapshots[0].blob).unwrap()
}

fn first_line(text: &str) -> &str {
    text.split_inclusive('\n').next().unwrap()
}

/// A digit-free word for each number, so no template folds two of them.
fn letters(i: usize) -> String {
    i.to_string()
        .bytes()
        .map(|b| (b'a' + (b - b'0')) as char)
        .collect()
}

/// Lines no template folds: each carries a distinct word of letters.
fn distinct_lines(count: usize) -> String {
    (0..count)
        .map(|i| format!("{} unit ready\n", letters(i)))
        .collect()
}

fn noise_lines(count: usize) -> String {
    (0..count)
        .map(|i| format!("compiling unit {i}\n"))
        .collect()
}

// Header and envelope.

#[test]
fn a_complete_view_has_one_short_header_line_and_no_footer() {
    let dir = tempfile::tempdir().unwrap();
    let raw = format!(
        "start\n{}fatal error: rare root cause\nend\n",
        "error: retry failed\nworking\n".repeat(1000)
    );
    let text = compress(dir.path(), raw.as_bytes(), 4096);
    let header = first_line(&text);
    assert_eq!(
        header,
        format!("[scopelet v5 {} complete]\n", short_id(&text))
    );
    assert!(header.len() <= 40, "{} header bytes", header.len());
    assert_eq!(text.matches("[scopelet ").count(), 1, "{text}");
    assert!(
        text.contains("\n2002 fatal error: rare root cause\n"),
        "{text}"
    );
    assert!(!text.contains("input:"), "{text}");
    assert_eq!(original(dir.path(), &text), raw.as_bytes());
}

/// A partial view counts its omissions and carries no recovery syntax: the
/// session guidance gives it. `expand` resolves the 12 characters like any
/// unique prefix.
#[test]
fn a_partial_view_counts_its_omissions_in_the_header() {
    let dir = tempfile::tempdir().unwrap();
    let raw = distinct_lines(3000);
    let text = compress(dir.path(), raw.as_bytes(), 4096);
    let header = first_line(&text);
    let id = short_id(&text);
    let rest = header
        .strip_prefix(&format!("[scopelet v5 {id} omitted="))
        .unwrap_or_else(|| panic!("{header}"));
    let (count, tail) = rest.split_once(';').unwrap();
    assert!(count.parse::<usize>().unwrap() > 0, "{header}");
    assert_eq!(tail, " gaps are not absence]\n");
    assert!(header.len() <= 70, "{} header bytes", header.len());
    assert!(!text.contains("display_complete"), "{text}");
    assert!(text.lines().nth(1).unwrap().starts_with("1-"), "{text}");
    assert_eq!(original(dir.path(), &text), raw.as_bytes());
    let found = assert_cmd::Command::new(assert_cmd::cargo::cargo_bin!("scopelet"))
        .args(["--cache-dir", dir.path().to_str().unwrap(), "expand"])
        .args([id, "--find", "unit ready"])
        .output()
        .unwrap();
    assert!(found.status.success(), "{found:?}");
}

/// An explicit compact query keeps its `source:` labels, and says when its
/// scan was incomplete, in the header only.
#[test]
fn an_explicit_query_keeps_its_sources_and_flags_an_incomplete_scan() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(Some(dir.path().into())).unwrap();
    let mut data = Dataset::default();
    data.records.push(Record {
        source: "src/lib.rs".into(),
        blob: None,
        start_line: Some(1),
        end_line: Some(1),
        text: "fn main() {}\n".into(),
        value: None,
        omitted_lines: None,
        text_truncated: false,
    });
    let complete = compress::compact(&data, &store, 4096).unwrap();
    assert_eq!(
        complete,
        format!(
            "[scopelet v5 {} complete]\nsrc/lib.rs:1 fn main() {{}}\n",
            short_id(&complete)
        )
    );
    data.incomplete("synthetic cap".into());
    let partial_scan = compress::compact(&data, &store, 4096).unwrap();
    let id = short_id(&partial_scan);
    assert_eq!(
        first_line(&partial_scan),
        format!("[scopelet v5 {id} scan_complete=false complete]\n")
    );
    assert!(store.resolve(id).is_ok());
}

/// Scopelet's own output is never compressed again, but only a marker at the
/// start of a line is one: source code quoting it is ordinary text.
#[test]
fn only_a_marker_at_a_line_start_means_already_compressed() {
    let dir = tempfile::tempdir().unwrap();
    let quoting: String = (0..400)
        .map(|i| format!("    let header_{i} = format!(\"[scopelet v5 {{id}}\");\n"))
        .collect();
    let text = compress(dir.path(), quoting.as_bytes(), 4096);
    assert!(text.starts_with("[scopelet v5 "), "{text}");
    // A view, or a note, at the start of a line passes through.
    let view = format!("{text}{}", "more\n".repeat(1000));
    let again =
        compress::automatic_decision(view.as_bytes(), Some(dir.path().into()), None, Some(4096))
            .map(|(view, _)| view)
            .unwrap();
    assert_eq!(again.as_ref(), view.as_bytes());
    let note = format!(
        "{}[scopelet capture_complete=false exit_code=1; saved output may be partial]\n",
        "line\n".repeat(1000)
    );
    let kept =
        compress::automatic_decision(note.as_bytes(), Some(dir.path().into()), None, Some(4096))
            .map(|(view, _)| view)
            .unwrap();
    assert_eq!(kept.as_ref(), note.as_bytes());
    // Views written before 1.0 are recognized alike.
    for old in [
        "[scopelet v4 0123456789abcdef complete]\n",
        "[scopelet compact-v3 artifact:0 x]\n",
    ] {
        let padded = format!("{old}{}", "padding line\n".repeat(400));
        let again = compress::automatic_decision(
            padded.as_bytes(),
            Some(dir.path().into()),
            None,
            Some(4096),
        )
        .map(|(view, _)| view)
        .unwrap();
        assert_eq!(again.as_ref(), padded.as_bytes());
    }
}

/// Found on a real `gh api` response: a view that cuts a line is not
/// complete, whatever it omits.
#[test]
fn a_cut_line_makes_the_header_partial() {
    let dir = tempfile::tempdir().unwrap();
    let giant = format!("start\n{}\nend\n", "x".repeat(20000));
    let text = compress(dir.path(), giant.as_bytes(), 4096);
    assert!(text.contains("text_truncated bytes=20000"), "{text}");
    let header = first_line(&text);
    assert!(!header.ends_with(" complete]\n"), "{header}");
    assert!(header.contains(" abridged=1;"), "{header}");
}

/// Found on a live Grep result: 600 lines sharing a template fold into one
/// `similar=600` line whose members differ (their file names), so the view
/// is not complete; an exact `repeat=N` hides nothing.
#[test]
fn a_template_fold_makes_the_header_partial() {
    let dir = tempfile::tempdir().unwrap();
    let raw: String = (0..600)
        .map(|i| {
            format!(
                "src/mod{}.rs:{}:fn handler() {{ refresh_token({i}); }}\n",
                i / 20,
                i % 20
            )
        })
        .collect();
    let text = compress(dir.path(), raw.as_bytes(), 4096);
    assert!(text.contains(" similar="), "{text}");
    assert!(!first_line(&text).ends_with(" complete]\n"), "{text}");
    assert!(first_line(&text).contains(" abridged="), "{text}");
}

/// A repeat reference carries the short ID and the facts, nothing more.
#[test]
fn a_repeat_reference_is_short() {
    let dir = tempfile::tempdir().unwrap();
    let log: String = (0..400)
        .map(|i| format!("worker {i} finished batch\n"))
        .collect();
    let event = json!({"hook_event_name":"PostToolUse","session_id":"r1","tool_name":"Bash","tool_input":{"command":"npm test"},"tool_response":{"stdout":log,"stderr":"","interrupted":false,"isImage":false}});
    let run = || -> String {
        hook(dir.path(), "claude", event.clone())["hookSpecificOutput"]["updatedToolOutput"]
            ["stdout"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let first = run();
    let second = run();
    assert_eq!(
        second,
        format!(
            "[scopelet v5 {} repeat: identical to output already shown in this conversation (400 lines)]\n",
            short_id(&first)
        )
    );
}

// Display copies and cut lines.

#[test]
fn colored_diagnostics_are_displayed_clean_and_recovered_with_their_codes() {
    let dir = tempfile::tempdir().unwrap();
    let raw = format!(
        "{}\x1b[31mFAILED\x1b[0m tests::alpha\n{}",
        "test ok\n".repeat(1500),
        "test ok\n".repeat(1500)
    );
    let text = compress(dir.path(), raw.as_bytes(), 4096);
    assert!(text.starts_with("[scopelet v5 "));
    assert!(text.contains(" FAILED tests::alpha\n"), "{text}");
    assert!(!text.contains('\x1b'), "{text}");
    assert_eq!(original(dir.path(), &text), raw.as_bytes());
}

#[test]
fn progress_bars_show_only_their_final_state() {
    let dir = tempfile::tempdir().unwrap();
    let raw = format!(
        "start\n{}10%\r50%\r100% done\nend\n",
        "building\n".repeat(1000)
    );
    let text = compress(dir.path(), raw.as_bytes(), 4096);
    assert!(text.contains("\n1002 100% done\n"), "{text}");
    assert!(!text.contains("10%"), "{text}");
    // The states it overwrote are not shown: the line is shown in part.
    assert!(
        first_line(&text).contains(" omitted=0 abridged=1;"),
        "{text}"
    );
    assert!(text.contains("\n2-1001 repeat=1000 building\n"), "{text}");
    assert_eq!(original(dir.path(), &text), raw.as_bytes());
}

/// A carriage return overwrites what a terminal shows, not what was printed.
/// An error under the next progress redraw was dropped and its line counted
/// as shown whole; a text whose only line ends are carriage returns became
/// its last row in a view called complete.
#[test]
fn text_overwritten_by_a_carriage_return_is_never_dropped_silently() {
    let dir = tempfile::tempdir().unwrap();
    let noise = "building\n".repeat(1000);
    let raw = format!(
        "{noise}10%\r\x1b[31merror\x1b[0m: disk full on /dev/sda1\r50%\r100% done\n{noise}"
    );
    let text = compress(dir.path(), raw.as_bytes(), 4096);
    assert!(
        text.contains("\n1001 error: disk full on /dev/sda1\u{240d}100% done\n"),
        "{text}"
    );
    assert!(
        first_line(&text).contains(" omitted=0 abridged=1;"),
        "{text}"
    );
    assert_eq!(original(dir.path(), &text), raw.as_bytes());

    // Many of them leave the last state its room: an error goes before the
    // warnings, whatever comes first, and what is left out is said to be.
    let warnings: String = (0..400)
        .map(|i| format!("warning: {} is old\r", letters(i)))
        .collect();
    let raw = format!("{noise}{warnings}error: disk full\r{warnings}100% done\n{noise}");
    let text = compress(dir.path(), raw.as_bytes(), 4096);
    assert!(text.contains("error: disk full\u{240d}"), "{text}");
    assert!(text.contains("\u{240d}100% done\n"), "{text}");
    assert!(
        first_line(&text).contains(" omitted=0 abridged=1;"),
        "{text}"
    );
    // One longer than that room is cut, not lost.
    let raw = format!("{noise}error: {}\r100% done\n{noise}", "é".repeat(2000));
    let text = compress(dir.path(), raw.as_bytes(), 4096);
    assert!(text.contains("error: éé"), "{text}");
    assert!(text.contains("\u{240d}100% done\n"), "{text}");
    assert!(
        first_line(&text).contains(" omitted=0 abridged=1;"),
        "{text}"
    );

    let rows: Vec<String> = (0..400)
        .map(|i| format!("row {i},value {}", i * 7))
        .collect();
    let raw = rows.join("\r");
    let text = compress(dir.path(), raw.as_bytes(), 4096);
    assert!(
        first_line(&text).contains(" omitted=0 abridged=1;"),
        "{text}"
    );
    // A line that overwrote nothing visible hides nothing.
    let text = compress(dir.path(), "step\r\r\n".repeat(1000).as_bytes(), 4096);
    assert!(first_line(&text).contains(" complete]"), "{text}");
}

#[test]
fn oversized_lines_are_cut_behind_a_marker_and_recovered_exactly() {
    let dir = tempfile::tempdir().unwrap();
    let giant = "é".repeat(6000);
    let text = compress(dir.path(), giant.as_bytes(), 4096);
    assert!(text.contains("\n1 text_truncated bytes=12000 éé"), "{text}");
    assert!(text.len() * 100 <= giant.len() * 15, "{} bytes", text.len());
    assert_eq!(original(dir.path(), &text), giant.as_bytes());

    let raw = format!(
        "{}{}\nerror: after the giant line\nend\n",
        "ok\n".repeat(200),
        "x".repeat(20000)
    );
    let text = compress(dir.path(), raw.as_bytes(), 4096);
    assert!(
        text.contains("\n201 text_truncated bytes=20000 xxx"),
        "{text}"
    );
    assert!(
        text.contains("\n202 error: after the giant line\n"),
        "{text}"
    );
    assert_eq!(original(dir.path(), &text), raw.as_bytes());
}

/// A JSON record is never split, but a document no whole record of which
/// fits (one large object) is shown by its source lines instead of passing
/// through whole: labels are absolute lines of the original text.
#[test]
fn oversized_json_records_fall_back_to_lines() {
    let dir = tempfile::tempdir().unwrap();
    let pods: Vec<_> = (0..300)
        .map(|i| {
            let state = if i == 141 {
                "CrashLoopBackOff"
            } else {
                "Running"
            };
            json!({"name": format!("api-{i}"), "restarts": i % 3, "state": state})
        })
        .collect();
    let raw = serde_json::to_string_pretty(&json!({"kind": "List", "items": pods})).unwrap();
    let text = compress(dir.path(), raw.as_bytes(), 4096);
    assert!(text.contains("\"CrashLoopBackOff\""), "{text}");
    assert!(text.lines().nth(1).unwrap().starts_with('1'), "{text}");
    assert!(!text.contains("#record="), "{text}");
    assert_eq!(original(dir.path(), &text), raw.as_bytes());

    // A minified document is one line: it is cut behind a marker.
    let raw = json!({"title": "keep me", "value": "x".repeat(50000)}).to_string();
    let text = compress(dir.path(), raw.as_bytes(), 4096);
    assert!(text.contains("\n1 text_truncated bytes="), "{text}");
    assert!(text.contains("\"title\":\"keep me\""), "{text}");
    assert_eq!(original(dir.path(), &text), raw.as_bytes());
}

/// Selection memory grows with the line count, so automatic compression has
/// a line limit.
#[test]
fn automatic_compression_has_a_line_limit() {
    let dir = tempfile::tempdir().unwrap();
    let raw: String = (0..150_000)
        .map(|i| format!("{i} ok\n"))
        .chain(std::iter::once("error: late failure\n".to_owned()))
        .collect();
    let text = compress(dir.path(), raw.as_bytes(), 4096);
    assert!(text.contains("error: late failure"), "{text}");
    let over: String = "ok\n".repeat(compress::AUTO_MAX_LINES + 1);
    let output =
        compress::automatic_decision(over.as_bytes(), Some(dir.path().into()), None, Some(4096))
            .map(|(view, _)| view)
            .unwrap();
    assert_eq!(output.as_ref(), over.as_bytes());
}

// Folding.

#[test]
fn dispersed_repetitions_fold_into_their_first_occurrence() {
    let dir = tempfile::tempdir().unwrap();
    let raw = format!(
        "start\n{}fatal error: rare root cause\nend\n",
        "error: retry failed\nworking\n".repeat(1000)
    );
    let text = compress(dir.path(), raw.as_bytes(), 4096);
    for expected in [
        "\n1 start\n",
        "\n2 repeat=1000 last=2000 error: retry failed\n",
        "\n3 repeat=1000 last=2001 working\n",
        "\n2002 fatal error: rare root cause\n",
        "\n2003 end\n",
        " complete]\n",
    ] {
        assert!(text.contains(expected), "{expected:?} missing in:\n{text}");
    }
    assert!(text.len() < 400, "{} bytes:\n{text}", text.len());
    assert_eq!(original(dir.path(), &text), raw.as_bytes());
}

#[test]
fn template_folding_keeps_the_rare_line_visible_among_noise() {
    let dir = tempfile::tempdir().unwrap();
    let noise: String = (0..1000)
        .map(|i| format!("progress {i:04}: {}\n", "unchanged ".repeat(12)))
        .collect();
    let half = noise.len() / 2;
    let raw = format!(
        "{}receipt audit-7139 amount=47 EUR{}\n{}",
        &noise[..half],
        " padding".repeat(20),
        &noise[half..]
    );
    let text = compress(dir.path(), raw.as_bytes(), 4096);
    assert!(
        text.contains("\n1 similar=1000 last=1001 progress 0000: unchanged "),
        "{text}"
    );
    assert!(
        text.contains("\n501 receipt audit-7139 amount=47 EUR padding"),
        "{text}"
    );
    assert!(first_line(&text).contains(" omitted=0 "), "{text}");
    assert_eq!(original(dir.path(), &text), raw.as_bytes());
}

/// Lines that differ only by their numbers are the evidence when the text
/// fits: only identical lines fold. A text too large still folds them.
#[test]
fn the_odd_number_among_similar_lines_is_shown() {
    let dir = tempfile::tempdir().unwrap();
    // No word of these lines reports a failure: only the number does.
    type Line = fn(usize, bool) -> String;
    let cases: [(&str, Line); 5] = [
        ("\" 500 ", |i, odd| {
            let status = if odd { 500 } else { 200 };
            format!(
                "10.0.0.9 [12:00:{:02}] \"GET /items/{i}\" {status} {}",
                i % 60,
                900 + i * 7
            )
        }),
        ("code 3", |i, odd| {
            format!(
                "job {i} exited with code {} after {i}ms",
                if odd { 3 } else { 0 }
            )
        }),
        ("ready=0", |i, odd| {
            format!("pod web-{i} ready={} age={}h", usize::from(!odd), i + 4)
        }),
        ("2 skipped", |i, odd| {
            format!("suite {i}: 40 passed, {} skipped", if odd { 2 } else { 0 })
        }),
        // A few ordinary values do not hide the rare one.
        ("status=503", |i, odd| {
            let status = if odd { 503 } else { [200, 204, 304][i % 3] };
            format!("request {i} status={status} bytes={}", i * 31)
        }),
    ];
    for (evidence, line) in cases {
        for odd in [0, 1, 437, 898, 899] {
            let raw: String = (0..900).map(|i| line(i, i == odd) + "\n").collect();
            let output = compress(dir.path(), raw.as_bytes(), 4096);
            assert!(
                output.contains(evidence),
                "{evidence:?} at line {} is not shown:\n{output}",
                odd + 1
            );
            assert!(output.contains(" similar=899 "), "{output}");
            assert!(output.len() < 512, "{output}");
            assert_eq!(original(dir.path(), &output), raw.as_bytes());
        }
    }
}

/// A value many lines have is as telling as a rare one when most lines have
/// another: one fold once spoke for the 86 jobs that failed.
#[test]
fn a_failing_value_is_shown_however_many_lines_have_it() {
    let dir = tempfile::tempdir().unwrap();
    for failing in [1, 86, 299] {
        // Spread over the text, never on its first or last line.
        let raw: String = (0..600)
            .map(|i| {
                let status = u8::from(
                    i % 599 != 0 && (i * failing + 300) / 600 != ((i + 1) * failing + 300) / 600,
                );
                format!("job {i} finished with status {status}\n")
            })
            .collect();
        let count = raw.matches("status 1").count();
        let output = compress(dir.path(), raw.as_bytes(), 4096);
        assert!(output.contains(" finished with status 1\n"), "{output}");
        assert!(output.contains(" finished with status 0\n"), "{output}");
        if count > 1 {
            assert!(output.contains(&format!(" similar={count} ")), "{output}");
        }
        assert!(output.lines().count() <= 5, "{output}");
    }
}

/// `0 failed` is no failure: a flood of them once took the room of the one
/// suite that has some.
#[test]
fn a_count_of_no_failure_never_hides_one() {
    let dir = tempfile::tempdir().unwrap();
    type Line = fn(usize, usize) -> String;
    let cases: [(&str, Line); 9] = [
        (": 9 passed, 3 failed", |i, failed| {
            let passed = if failed > 0 { 9 } else { 11 + i % 40 };
            format!("suite_{i:03}: {passed} passed, {failed} failed")
        }),
        ("Failed: 3,", |i, failed| {
            format!("Passed: {}, Failed: {failed}, Skipped: 1", i + 7)
        }),
        ("errors=3 ", |i, failed| {
            format!("shard={i} errors={failed} rows={}", i * 13)
        }),
        ("\"failed\": 3}", |i, failed| {
            format!("shard {i} {{\"rows\": {}, \"failed\": {failed}}}", i * 13)
        }),
        ("3 errors", |i, failed| {
            format!("module {i} compiled with {failed} errors in {i}ms")
        }),
        ("warnings=0 errors=3", |i, failed| {
            format!("shard={i} warnings=0 errors={failed} rows={}", i * 13)
        }),
        ("warnings: 0 errors: 3", |i, failed| {
            format!("shard {i} warnings: 0 errors: {failed}")
        }),
        (": 3 errors, 2 notes", |i, failed| {
            format!("module {i}: {failed} errors, 2 notes")
        }),
        ("2 passed 3 failed 1 skipped", |i, failed| {
            format!("suite {i} 2 passed {failed} failed {} skipped", failed / 3)
        }),
    ];
    for (evidence, line) in cases {
        for at in [1, 250, 598] {
            let raw: String = (0..600)
                .map(|i| line(i, if i == at { 3 } else { 0 }) + "\n")
                .collect();
            for profile in [None, Some(Profile::Tests), Some(Profile::Logs)] {
                let output = anchored(dir.path(), &raw, profile, &[]);
                assert!(output.contains(evidence), "{evidence:?}:\n{output}");
                assert!(output.len() < 1024, "{output}");
            }
        }
    }
}

/// Six jobs of one shape after a long build, the fourth with its own counts.
fn six_jobs(line: impl Fn(usize) -> String) -> String {
    let jobs: String = (0..6).map(|i| line(i) + "\n").collect();
    format!("{}summary:\n{jobs}", distinct_lines(900))
}

/// The zero of `warnings=0 errors=4` is the warnings': read as the errors'
/// count it folded the one job that failed behind those that did not. Too few
/// lines share the template for its rare number to be shown apart.
#[test]
fn a_zero_before_a_label_is_the_value_of_the_label_before_it() {
    let dir = tempfile::tempdir().unwrap();
    for shape in [
        "job 03 lint: warnings=0 errors=4",
        "job 03 lint: failed=0 errors=4",
        "job 03 lint: warnings=0 failed=4",
        "job 03 lint: warnings = 0 errors = 4",
        "job 03 lint: warnings: 0 errors: 4",
        "job 03 lint: warnings: 0 errors:4",
        "job 03 lint: warnings: 0 errors 4",
        "job 03 lint: warnings 0 errors 4",
        "job 03 lint: warnings 0 errors: 4",
        "job 03 lint: warnings 0 errors=4",
        "job 03 lint: warnings\t0\terrors\t4",
        "job 03 lint: warnings -> 0 errors -> 4",
        "job 03 lint: warnings=0 error(s)=4",
        "job 03 lint: warnings=0 errors(4)",
        "job 03 lint: \"warnings\": 0 \"errors\": 4",
        "job 03 lint: passed: 0 tests failed: 4",
        "job 03: FAIL=0 ERROR=4",
        "FAIL=0 ERROR=4 job=3",
        "host-3 : ok=9    changed=2    unreachable=0    failed=4    skipped=0",
        // Failures under a label no vocabulary knows.
        "host-3 : ok=9    changed=2    unreachable=4    failed=0    skipped=0",
        "job 03: failed=0 crashed=4",
        "job 03: 0 failed, 4 broken",
    ] {
        let raw = six_jobs(|i| {
            let line = shape.replacen('3', &i.to_string(), 1);
            if i == 3 { line } else { line.replace('4', "0") }
        });
        for profile in [None, Some(Profile::Tests), Some(Profile::Logs)] {
            let output = anchored(dir.path(), &raw, profile, &[]);
            assert!(output.contains(shape), "{shape:?} hidden:\n{output}");
        }
    }
}

/// A failure counted under a label no vocabulary knows, in as many values as a
/// template of so few lines cannot show apart.
#[test]
fn a_few_lines_that_count_no_failure_are_all_shown() {
    let dir = tempfile::tempdir().unwrap();
    for lines in [6, 12, 20, 31] {
        let line = |i: usize| {
            let crashed = if i % 4 == 1 { i } else { 0 };
            format!("job {i}: failed=0 crashed={crashed}\n")
        };
        let jobs: String = (0..lines).map(line).collect();
        let raw = format!("{}summary:\n{jobs}", distinct_lines(900));
        let output = compress(dir.path(), raw.as_bytes(), 4096);
        for i in 0..lines {
            assert!(output.contains(&line(i)), "{lines} lines, {i}:\n{output}");
        }
    }
}

/// However many they are, those with another count beside it are not said to be
/// like the line without any.
#[test]
fn a_line_that_counts_nothing_does_not_speak_for_one_that_does() {
    let dir = tempfile::tempdir().unwrap();
    for word in ["timed out", "crashed", "unreachable"] {
        let line = |i: usize| {
            let bad = if i % 5 == 2 { i / 5 + 1 } else { 0 };
            format!(
                "suite {i}: {} passed, 0 failed, {bad} {word}\n",
                60 + i % 40
            )
        };
        let suites: String = (1..=200).map(line).collect();
        let raw = format!("{}summary:\n{suites}", distinct_lines(900));
        let output = compress(dir.path(), raw.as_bytes(), 4096);
        assert!(output.contains(&line(2)), "{word}:\n{output}");
        assert!(output.contains("similar=40"), "{word}:\n{output}");
    }
}

/// The same with more lines, and more values than a template shows apart.
#[test]
fn many_values_after_a_zero_are_not_folded_behind_it() {
    let dir = tempfile::tempdir().unwrap();
    type Line = fn(usize, usize, usize) -> String;
    let cases: [(&str, Line); 3] = [
        ("errors=", |i, passed, errors| {
            format!("suite {i}: passed={passed} failed=0 errors={errors}")
        }),
        ("errors: ", |i, passed, errors| {
            format!("suite {i}: passed: {passed} failed: 0 errors: {errors}")
        }),
        ("ERROR=", |i, passed, errors| {
            format!("suite {i}: PASS={passed} FAIL=0 ERROR={errors}")
        }),
    ];
    for (label, line) in cases {
        let raw: String = (0..600)
            .map(|i| {
                let errors = if i % 50 == 7 { i / 50 + 1 } else { 0 };
                line(i, i * 7 % 501, errors) + "\n"
            })
            .collect();
        let output = compress(dir.path(), raw.as_bytes(), 4096);
        for errors in 1..=12 {
            let count = format!("{label}{errors}\n");
            assert!(output.contains(&count), "{count:?} hidden:\n{output}");
        }
    }
}

/// A number that names something is not a count: these lines report a failure.
#[test]
fn a_zero_that_counts_nothing_leaves_a_failure_its_rank() {
    let dir = tempfile::tempdir().unwrap();
    for failure in [
        "job 0 failed",
        "shard-0 failed",
        "  12:0  error  Parsing stopped here",
        "KeyError: 0",
        "Error: 0",
        "error: 0 is not a valid index",
        "3 passed, 10 failed",
        "failed: 0x1f",
        "errors: 0.5% of requests",
        "0 passed, 2 failed, 0 errors",
        "worker 0 error rate above threshold",
    ] {
        let raw = format!(
            "{}{failure}\n{}",
            distinct_lines(400),
            distinct_lines(800)
                .lines()
                .skip(400)
                .map(|l| format!("{l}\n"))
                .collect::<String>()
        );
        let output = compress(dir.path(), raw.as_bytes(), 4096);
        assert!(output.contains(failure), "{failure:?}:\n{output}");
    }
}

/// A `#` of the text is not a number: a line holding one was read as the
/// template of the numbered lines, whose rare number it does not have.
#[test]
fn a_hash_sign_is_not_a_masked_number() {
    let dir = tempfile::tempdir().unwrap();
    let raw = |hash: &str| {
        let jobs: String = (1..301)
            .map(|i| format!("job {i} finished with status 0\n"))
            .collect();
        format!("{jobs}job 301 finished with status 7\n{hash}")
    };
    for hash in [
        "job # finished with status 0\n",
        "job 9 finished with status #\n",
        "job # finished with status #\n",
        "job ## finished with status 7\n",
    ] {
        for raw in [raw(hash), format!("{hash}{}", raw(hash))] {
            let output = compress(dir.path(), raw.as_bytes(), 4096);
            assert!(output.contains(hash), "{output}");
            assert!(
                output.contains("job 301 finished with status 7"),
                "{output}"
            );
            assert!(output.contains(" similar=300 "), "{output}");
        }
    }
}

#[test]
fn numbers_that_only_count_or_tell_the_time_still_fold_together() {
    let dir = tempfile::tempdir().unwrap();
    for (raw, folded) in [
        // Counters, sizes and durations: no value is the usual one.
        (
            (0..900)
                .map(|i| format!("chunk {i} of 900: {} bytes in {}ms\n", i * 7 % 501, i % 40))
                .collect::<String>(),
            " similar=900 ",
        ),
        // The hour turns over near the end; a duration is a measurement.
        (
            (0..900)
                .map(|i| {
                    let (hour, minute) = if i < 850 { (23, i / 15) } else { (0, 0) };
                    let spent = u8::from(i % 97 == 0);
                    format!(
                        "{hour:02}:{minute:02}:{:02} tick {i} in {spent}ms\n",
                        i % 60
                    )
                })
                .collect(),
            " similar=900 ",
        ),
    ] {
        let output = compress(dir.path(), raw.as_bytes(), 4096);
        assert_eq!(output.lines().count(), 2, "{output}");
        assert!(output.contains(folded), "{output}");
    }
}

#[test]
fn odd_numbers_never_flood_the_view_or_crowd_out_a_failure() {
    let dir = tempfile::tempdir().unwrap();
    // Forty shapes of line, each with rare values in several places.
    let mut raw = String::new();
    for i in 0..8000 {
        let rare = |n: usize| if i % 97 == n { 1 + i % 5 } else { 0 };
        raw += &format!(
            "{} row {i} {} {} {} {}\n",
            letters(100 + i % 40),
            rare(1),
            rare(2),
            rare(3),
            rare(4)
        );
        if i == 4000 {
            raw += "error: checksum mismatch\n  expected 0xaa\n  received 0xbb\n";
        }
    }
    let output = compress(dir.path(), raw.as_bytes(), 4096);
    for evidence in ["error: checksum mismatch", "expected 0xaa", "received 0xbb"] {
        assert!(output.contains(evidence), "{output}");
    }
}

/// Each of many templates with its rare number: together they once took the
/// room of the one failure's detail.
#[test]
fn rare_numbers_of_many_templates_leave_a_failure_its_detail() {
    let dir = tempfile::tempdir().unwrap();
    let suites = |from: usize| -> String {
        (from..from + 120)
            .flat_map(|suite| {
                (0..12).map(move |shard| {
                    let retries = usize::from(shard == 5);
                    let suite = letters(suite);
                    format!("suite {suite} shard {shard} done, retries {retries}, skipped 0\n")
                })
            })
            .collect()
    };
    let failure = "FAIL src/cart.test.ts\n  ● cart › applies the discount\n\n    expect(received).toBe(expected)\n\n    Expected: 90\n    Received: 100\n\n      at Object.toBe (src/cart.test.ts:17:22)\n";
    let raw = format!("{}{failure}{}", suites(100), suites(300));
    for profile in [None, Some(Profile::Tests), Some(Profile::Logs)] {
        let text = anchored(dir.path(), &raw, profile, &[]);
        for line in ["applies the discount", "Expected: 90", "Received: 100"] {
            assert!(text.contains(line), "{line:?} missing in:\n{text}");
        }
        // Some are still shown, with the room that is left.
        assert!(text.contains("retries 1"), "{text}");
    }
}

#[test]
fn similar_lines_fold_only_when_the_text_does_not_fit() {
    let dir = tempfile::tempdir().unwrap();
    let run = |failures: usize| {
        format!(
            "{}case runs 96 failures {failures}\n",
            "Terminated: 15\n".repeat(90)
        )
    };
    let raw = format!("{}{}", run(5), run(3));
    let text = compress(dir.path(), raw.as_bytes(), 4096);
    assert!(text.contains("case runs 96 failures 5\n"), "{text}");
    assert!(text.contains("case runs 96 failures 3\n"), "{text}");
    assert!(!text.contains("similar="), "{text}");
    assert!(text.contains(" repeat=180 "), "{text}");
    assert_eq!(
        first_line(&text),
        format!("[scopelet v5 {} complete]\n", short_id(&text))
    );

    let raw: String = (0..3000)
        .map(|i| format!("case runs {i} failures 0\n"))
        .collect();
    let text = compress(dir.path(), raw.as_bytes(), 4096);
    assert!(text.contains(" similar=3000 "), "{text}");
    assert_eq!(original(dir.path(), &text), raw.as_bytes());
}

/// A diagnostic word inside a path, a module path or a file name is a name,
/// not an outcome: `src/errors/e1.rs` and `Error::new` are ordinary lines that
/// fold, and the real error is not crowded out by them.
#[test]
fn diagnostic_words_inside_paths_and_names_are_not_diagnostics() {
    let dir = tempfile::tempdir().unwrap();
    let names: String = (0..300)
        .map(|i| format!("checked src/errors/e{i}.rs, failure_{i}.py and Error::new({i})\n"))
        .collect();
    let raw = format!("start\n{names}error: real failure here\n{names}end\n");
    let text = compress(dir.path(), raw.as_bytes(), 1024);
    assert!(text.contains(" error: real failure here\n"), "{text}");
    assert!(text.contains("similar=600"), "{text}");
    assert_eq!(text.matches("checked src/errors").count(), 1, "{text}");
}

/// A flood of one error differing only by its timestamp is one diagnostic
/// repeated: it folds, its counters stay visible, and the rare fatal line
/// among it is shown.
#[test]
fn timestamped_diagnostics_fold_and_keep_their_identifiers() {
    let dir = tempfile::tempdir().unwrap();
    let mut raw = String::new();
    for i in 0..1200 {
        let ts = format!(
            "2026-09-30T12:{:02}:{:02}.{:03}Z",
            i / 60 % 60,
            i % 60,
            i * 7 % 1000
        );
        if i == 900 {
            raw.push_str(&format!("{ts} FATAL migration 0042 failed: no relation\n"));
        } else {
            raw.push_str(&format!(
                "{ts} ERROR conn refused 10.0.3.7:5432 (attempt {}/2)\n",
                i % 2 + 1
            ));
        }
    }
    let text = compress(dir.path(), raw.as_bytes(), 4096);
    assert!(
        text.contains("FATAL migration 0042 failed: no relation"),
        "{text}"
    );
    assert!(text.contains("(attempt 1/2)"), "{text}");
    assert!(text.contains("(attempt 2/2)"), "{text}");
    assert!(text.contains("similar=600"), "{text}");
    assert!(first_line(&text).contains(" omitted=0 "), "{text}");
}

// Diagnostic-first selection.

#[test]
fn crowded_distinct_diagnostics_keep_first_and_final_evidence() {
    let dir = tempfile::tempdir().unwrap();
    let middle = (0..1000)
        .map(|i| format!("error: case {i} failed\n"))
        .collect::<String>();
    let raw = format!("running 1000 tests\n{middle}final status: 1000 failed; exit=7\n");
    let text = compress(dir.path(), raw.as_bytes(), 1024);
    assert!(text.contains("running 1000 tests\n"), "{text}");
    assert!(text.contains(" error: case 0 failed\n"), "{text}");
    assert!(text.contains(" error: case 999 failed\n"), "{text}");
    assert!(
        text.contains("final status: 1000 failed; exit=7\n"),
        "{text}"
    );
    assert!(first_line(&text).contains(" omitted="), "{text}");
}

#[test]
fn failures_that_never_say_error_survive_noise() {
    let dir = tempfile::tempdir().unwrap();
    let failures = [
        "Segmentation fault (core dumped)",
        "main.o: undefined reference to `parse_config'",
        "ld: symbol(s) not found for architecture arm64",
        "E: Unable to locate package libfoo-dev",
        "bash: line 3: terraform: command not found",
        "cat: conf/app.toml: No such file or directory",
        "mkdir: /srv/data: Permission denied",
        "Out of memory: Killed process 4121 (node)",
        "2026-12-01 07:00:01 CRITICAL db: replica lost",
        "ERR_PNPM_OUTDATED_LOCKFILE  Cannot install",
        "connect ECONNREFUSED 127.0.0.1:5432",
        "CONFLICT (content): Merge conflict in src/app.rs",
        "terminate called after throwing an instance of 'std::bad_alloc'",
        "make: *** [Makefile:12: build] Terminated, exit status 2",
        "Process completed with exit code 137.",
        "not ok 14 - parses a trailing comma",
        "7 vulnerabilities (2 moderate, 5 high)",
        "40 examples, 3 failures",
        "Failures: 2",
        " ! [rejected]        main -> main (non-fast-forward)",
        "web-7d9c 0/1 CrashLoopBackOff 12",
        "  # aws_db_instance.main must be replaced",
        "  # aws_s3_bucket.logs will be destroyed",
        "curl: (28) Operation timed out after 5000 milliseconds",
    ];
    for failure in failures {
        let noise = distinct_lines(3000);
        let (before, after) = noise.split_at(noise.len() / 2);
        let (head, rest) = after.split_once('\n').unwrap();
        let raw = format!("{before}{head}\n{failure}\n{rest}");
        let text = compress(dir.path(), raw.as_bytes(), 4096);
        assert!(text.contains(failure), "{failure:?} missing in:\n{text}");
    }
    // A run that went well says these words too: such a line is no outcome,
    // so it does not cut the ordinary lines to a quarter of the budget.
    for success in [
        "Process completed with exit code 0.",
        "found 0 vulnerabilities",
        "40 examples, 0 failures",
        "Failures: 0",
        "case runs 12 failures 0",
        "ok 14 - not ok lines are parsed",
        "job exited with status 0",
        "read timeout set to 30s",
        "conflict resolution: ours",
    ] {
        let noise = distinct_lines(3000);
        let (before, after) = noise.split_at(noise.len() / 2);
        let (head, rest) = after.split_once('\n').unwrap();
        let raw = format!("{before}{head}\n{success}\n{rest}");
        let text = compress(dir.path(), raw.as_bytes(), 4096);
        assert!(text.len() > 3000, "{success:?} ranks:\n{text}");
    }
}

#[test]
fn lines_that_only_hint_at_a_failure_go_before_ordinary_ones() {
    let dir = tempfile::tempdir().unwrap();
    let hints = [
        "cp: /mnt/y: No space left on device",
        "Connection reset by peer",
        "Module not found: Can't resolve './missing' in '/app/src'",
        "x509: certificate signed by unknown authority",
        "Bad credentials",
    ];
    let noise = distinct_lines(3000);
    let lines: Vec<&str> = noise.lines().collect();
    let mut raw = String::new();
    for (block, hint) in lines.chunks(600).zip(hints) {
        raw += &format!("{}\n{hint}\n", block.join("\n"));
    }
    raw += "last line\n";
    let text = compress(dir.path(), raw.as_bytes(), 4096);
    for hint in hints {
        assert!(text.contains(hint), "{hint:?} missing in:\n{text}");
    }
    // They are no outcome: ordinary lines fill the rest of the budget.
    assert!(text.len() > 3000, "{text}");

    // Any number of them leaves a diagnostic its context.
    let hints: String = (0..400)
        .map(|i| format!("{} is missing or unknown\n", letters(i)))
        .collect();
    let detail = "error: checksum mismatch\n  expected aa\n  received bb\n  in part cc\n";
    let raw = format!("{hints}{detail}{hints}");
    let text = compress(dir.path(), raw.as_bytes(), 1024);
    assert!(text.contains("error: checksum mismatch"), "{text}");
    for line in ["expected aa", "received bb", "in part cc"] {
        assert!(text.contains(line), "{line:?} missing in:\n{text}");
    }
}

/// Many lines saying one thing are one fact: they once ranked with the only
/// compiler error among them, and filled the view without it.
#[test]
fn a_flood_of_one_phrase_never_crowds_out_an_explicit_error() {
    let dir = tempfile::tempdir().unwrap();
    let flood = |from: usize, line: &dyn Fn(&str) -> String| -> String {
        (from..from + 150)
            .map(|i| line(&letters(i)) + "\n")
            .collect()
    };
    let error = "src/parser.c:88:12: error: use of undeclared identifier 'tok'\n";
    let detail = "  88 |   return tok;\n     |          ^\n";
    type Line = fn(&str) -> String;
    let phrases: [Line; 8] = [
        |w| format!("rm: build/{w}.o: No such file or directory"),
        |w| format!("cp: assets/{w}.png: Permission denied"),
        |w| format!("{w}.o: undefined reference to `run'"),
        |w| format!("sh: {w}: command not found"),
        |w| format!("not ok 12 - {w} is ready"),
        |w| format!("2026-12-01 07:00:01 CRITICAL {w}: replica lost"),
        |w| format!("{w} cannot be reached: connection refused"),
        |w| format!("{w} is missing or unknown"),
    ];
    for (k, before) in phrases.iter().enumerate() {
        let after = phrases[(k + 1) % phrases.len()];
        let (before_error, after_error) = (flood(100, before), flood(500, &after));
        let raw = format!("start\n{before_error}{error}{detail}{after_error}end\n");
        let text = compress(dir.path(), raw.as_bytes(), 4096);
        for line in [error, "return tok;"] {
            assert!(text.contains(line), "{line:?} missing in:\n{text}");
        }
        // They are not hidden either: the first and the last stay.
        assert!(text.contains(&before(&letters(100))), "{text}");
        assert!(text.contains(&after(&letters(649))), "{text}");
    }
    // Alone, a phrase leaves the ordinary lines the whole budget: what it is
    // about may be told by any of them.
    let raw = format!(
        "{}{}\n{}",
        distinct_lines(600),
        phrases[1]("logo"),
        distinct_lines(600)
    );
    let text = compress(dir.path(), raw.as_bytes(), 4096);
    assert!(text.contains("logo.png: Permission denied"), "{text}");
    assert!(text.len() > 3000, "{text}");
    // One failure of another program stands out of a flood in its own words.
    let raw = format!(
        "{}python3: can't open file 'run.py': No such file or directory\n{}",
        flood(100, &phrases[0]),
        flood(300, &phrases[0])
    );
    let text = compress(dir.path(), raw.as_bytes(), 4096);
    assert!(text.contains("can't open file 'run.py'"), "{text}");
    // As JSON lines, where each row carries its message.
    let row = |i: usize, message: String| json!({"n": i, "at": letters(i), "message": message});
    let rows: String = (0..301)
        .map(|i| match i {
            150 => row(i, error.trim().into()),
            _ => row(i, phrases[i / 151](&letters(100 + i))),
        })
        .map(|row| format!("{row}\n"))
        .collect();
    let text = compress(dir.path(), rows.as_bytes(), 4096);
    assert!(text.contains("undeclared identifier 'tok'"), "{text}");
}

/// A block's `file=PATH more=N` can cost more than the short paths it takes
/// off its lines: the view was then over its budget, and given up.
#[test]
fn a_search_over_many_short_paths_still_fits_its_budget() {
    let dir = tempfile::tempdir().unwrap();
    for matches in [2, 3, 12] {
        let raw: String = (0..400)
            .flat_map(|file| {
                (0..matches).map(move |line| {
                    let (path, word) = (letters(file), letters(file * 12 + line));
                    format!("{path}:{}:{word}\n", line + 1)
                })
            })
            .collect();
        for budget in [1024, 4096, 8192] {
            if raw.len() < 2 * budget {
                continue;
            }
            let view = compress::automatic_decision(
                raw.as_bytes(),
                Some(dir.path().to_path_buf()),
                Some(Profile::Search),
                Some(budget),
            );
            let (view, _) = view.unwrap_or_else(|e| panic!("{matches} {budget}: {e:#}"));
            assert!(view.starts_with(b"[scopelet v5 ") && view.len() <= budget);
            assert!(
                view.len() * 10 > budget * 9,
                "{matches} {budget}: {}",
                view.len()
            );
        }
    }
}

#[test]
fn files_a_search_could_not_read_do_not_hide_its_match() {
    let dir = tempfile::tempdir().unwrap();
    let denied = |from: usize| -> String {
        (from..from + 200)
            .map(|i| format!("grep: /srv/{}/keys: Permission denied\n", letters(i)))
            .collect()
    };
    let found = "/srv/app/config.toml:12:listen_port = 8443\n";
    let raw = format!("{}{found}{}", denied(100), denied(300));
    let text = anchored(dir.path(), &raw, Some(Profile::Search), &[]);
    assert!(text.contains("config.toml:12:listen_port = 8443"), "{text}");
}

/// Every match of a search for `error` is a diagnostic: the line that says a
/// place could not be read, so that matches may be missing, once went last.
#[test]
fn a_search_for_errors_still_says_what_it_could_not_read() {
    let dir = tempfile::tempdir().unwrap();
    let matches = |from: usize| -> String {
        (from..from + 300)
            .map(|i| {
                let w = letters(i);
                format!(
                    "src/{w}.rs:{}:    return Err(error(\"{w} failed\"));\n",
                    i + 3
                )
            })
            .collect()
    };
    for said in [
        "grep: /srv/private/keys: Permission denied",
        "rg: ./private: Permission denied (os error 13)",
        "find: ‘/root’: Permission denied",
    ] {
        let raw = format!("{}{said}\n{}", matches(100), matches(400));
        let text = anchored(dir.path(), &raw, Some(Profile::Search), &[]);
        assert!(text.contains(said), "{text}");
        // Many of them leave the matches their room.
        let many: String = (100..400)
            .map(|i| format!("grep: /srv/{}/keys: Permission denied\n", letters(i)))
            .collect();
        let raw = format!("{}{said}\n{many}{}", matches(100), matches(400));
        let text = anchored(dir.path(), &raw, Some(Profile::Search), &[]);
        assert!(text.contains(": Permission denied"), "{text}");
        assert!(text.matches("return Err(").count() > 40, "{text}");
    }
}

#[test]
fn diagnostic_vocabulary_and_frames_survive_noise() {
    let dir = tempfile::tempdir().unwrap();
    let facts = [
        "error[E0308]: mismatched types",
        "error TS2322: Type 'string' is not assignable",
        "npm ERR! code ELIFECYCLE",
        "FAILED tests/test_alpha.py::test_beta - AssertionError",
        "    at Object.<anonymous> (/app/src/index.js:10:5)",
        "  File \"/app/main.py\", line 12, in <module>",
        "fatal: not a git repository",
        "✗ 3 of 12 checks",
        "    TypeError: Cannot read properties of undefined (reading 'id')",
        "Caused by: java.lang.NullPointerException: name is null",
        "\tat com.acme.billing.Invoice.total(Invoice.java:88)",
        // Java identifiers may be Unicode: a frame stays a frame.
        "\tat com.acme.société.Facture.total(Facture.java:91)",
        "--- FAIL: TestRefresh (0.00s)",
        "\t/work/app/auth/session.go:88 +0x1d",
        "  --> src/cache.rs:17:9",
        "✖ 3 problems (1 error, 2 warnings)",
    ];
    // Foldable noise leaves room for anything; distinct noise only leaves
    // room for lines ranked as diagnostics or their context.
    let distinct = |block: usize| -> String {
        distinct_lines(200 * (block + 1))
            .lines()
            .skip(200 * block)
            .map(|line| format!("{line}\n"))
            .collect()
    };
    let foldable = |_| noise_lines(200);
    let generators: [&dyn Fn(usize) -> String; 2] = [&foldable, &distinct];
    for noise in generators {
        let mut raw = String::new();
        for (block, fact) in facts.iter().enumerate() {
            raw.push_str(&noise(block));
            raw.push_str(fact);
            raw.push('\n');
        }
        raw.push_str(&noise(facts.len()));
        let text = compress(dir.path(), raw.as_bytes(), 4096);
        for fact in facts {
            assert!(text.contains(fact), "{fact:?} missing in:\n{text}");
        }
        assert_eq!(original(dir.path(), &text), raw.as_bytes());
    }
}

#[test]
fn warnings_do_not_evict_errors_from_a_small_budget() {
    let dir = tempfile::tempdir().unwrap();
    let warnings: String = (0..300)
        .map(|i| format!("warning: unused variable `w{i}`\n"))
        .collect();
    let errors: String = (0..300)
        .map(|i| format!("error: cannot find value `v{i}` in this scope\n"))
        .collect();
    let raw = format!("compiling\n{warnings}{errors}done\n");
    let text = compress(dir.path(), raw.as_bytes(), 1024);
    let errors_shown = text.matches("error: cannot find").count();
    let warnings_shown = text.matches("warning: unused").count();
    assert!(errors_shown >= 5, "{errors_shown} errors in:\n{text}");
    assert!(warnings_shown <= 1, "{warnings_shown} warnings in:\n{text}");
}

/// The rustc build of a live task: an error among 2,000 warnings, each with
/// its own `-->` location. The error's location ranks with the error, so it
/// is not lost among the warnings' locations.
#[test]
fn an_error_keeps_its_location_among_a_flood_of_warnings() {
    let dir = tempfile::tempdir().unwrap();
    for count in [2000, 300] {
        let mut raw = String::new();
        for i in 0..count {
            raw.push_str(&format!("warning: unused variable `x_{}`\n", letters(i)));
            let module = if i % 97 == 0 {
                "src/ledger/settled.rs".to_owned()
            } else {
                format!("src/mod_{}.rs", letters(i % 40))
            };
            raw.push_str(&format!("  --> {module}:{}:9\n", i % 300 + 1));
            if i == count * 2 / 3 {
                raw.push_str("error[E0308]: mismatched types\n  --> src/ledger/settle.rs:88:17\n");
            }
        }
        raw.push_str(&format!(
            "error: could not compile `ledger` (lib) due to 1 previous error; {count} warnings emitted\n"
        ));
        let output = compress::automatic_decision(
            raw.as_bytes(),
            Some(dir.path().into()),
            Some(Profile::Tests),
            Some(4096),
        )
        .map(|(view, _)| view)
        .unwrap();
        let text = String::from_utf8(output.into_owned()).unwrap();
        assert!(text.len() <= 4096, "{}", text.len());
        assert!(text.contains("error[E0308]: mismatched types"), "{text}");
        assert!(
            text.contains("src/ledger/settle.rs:88:17"),
            "{count}: {text}"
        );
        assert_eq!(original(dir.path(), &text), raw.as_bytes());
    }
}

#[test]
fn the_final_summary_survives_a_flood_of_failures() {
    let dir = tempfile::tempdir().unwrap();
    let failures: String = (0..500)
        .map(|i| format!("test module::case_{i} ... FAILED\n"))
        .collect();
    let raw = format!(
        "running 500 tests\n{failures}\nfailures:\n\ntest result: FAILED. 0 passed; 500 failed; 0 ignored\n\nerror: test failed, to rerun pass `--lib`\n"
    );
    let text = compress(dir.path(), raw.as_bytes(), 1024);
    assert!(
        text.contains("test result: FAILED. 0 passed; 500 failed; 0 ignored\n"),
        "{text}"
    );
    assert!(text.contains("test module::case_0 ... FAILED\n"), "{text}");
    assert!(
        text.contains("test module::case_499 ... FAILED\n"),
        "{text}"
    );
}

#[test]
fn contiguous_selected_lines_form_a_range_block_with_derivable_labels() {
    let dir = tempfile::tempdir().unwrap();
    let context = [
        "  --> src/lib.rs:12:9",
        "   |",
        "12 |     let total = alpha + beta;",
        "   |                         ^^^^ not found in this scope",
        "   |",
        "help: a local variable with a similar name exists",
        "   |",
        "12 |     let total = alpha + gamma;",
    ];
    let raw = format!(
        "{}error[E0425]: cannot find value\n{}\n{}",
        noise_lines(500),
        context.join("\n"),
        noise_lines(500)
    );
    let text = compress(dir.path(), raw.as_bytes(), 4096);
    let lines: Vec<&str> = text.lines().collect();
    let header = lines
        .iter()
        .position(|l| l.starts_with("501-"))
        .unwrap_or_else(|| panic!("no range block in:\n{text}"));
    let (a, b) = lines[header].split_once('-').unwrap();
    let (a, b): (usize, usize) = (a.parse().unwrap(), b.parse().unwrap());
    assert!(b - a >= 2, "{text}");
    let source: Vec<&str> = raw.lines().collect();
    for (k, line) in lines[header + 1..=header + 1 + b - a].iter().enumerate() {
        let body = line
            .strip_prefix(' ')
            .unwrap_or_else(|| panic!("{line:?} in:\n{text}"));
        assert_eq!(body, source[a - 1 + k], "line {} in:\n{text}", a + k);
    }
    assert_eq!(original(dir.path(), &text), raw.as_bytes());
}

#[test]
fn ordinary_lines_are_capped_only_when_diagnostics_cannot_show_them_all() {
    let dir = tempfile::tempdir().unwrap();
    let raw = format!(
        "{}error: unit zulu failed\n{}",
        distinct_lines(500),
        distinct_lines(500)
    );
    let text = compress(dir.path(), raw.as_bytes(), 4096);
    assert!(text.contains(" error: unit zulu failed\n"), "{text}");
    assert!(!first_line(&text).contains(" omitted=0"), "{text}");
    assert!(text.len() < 2048, "{} bytes:\n{text}", text.len());
    assert!(text.contains("\n1-"), "{text}");

    // An ordinary listing without diagnostics still fills the budget.
    let listing = distinct_lines(1000);
    let text = compress(dir.path(), listing.as_bytes(), 4096);
    assert!(text.len() > 3500, "{} bytes:\n{text}", text.len());
    assert!(!first_line(&text).contains(" omitted=0"), "{text}");
}

/// Deterministic pseudo-random generator; no dependency, reproducible failures.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.0 >> 33
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() as usize) % n
    }
}

/// A mix of the shapes the view treats specially: repeats, escapes,
/// carriage-return rewrites, oversized lines, diagnostics, non-ASCII and
/// near-identical lines.
fn generated_input(seed: u64, lines: usize) -> String {
    let mut rng = Rng(seed);
    let mut out = String::new();
    for i in 0..lines {
        match rng.below(9) {
            0 => out.push_str("building the workspace\n"),
            1 => out.push_str(&format!("progress {:05}: {}\n", i, "unchanged ".repeat(3))),
            2 => out.push_str(&format!("\x1b[31merror\x1b[0m: case {i} failed\n")),
            3 => out.push_str(&format!("  at handler (/app/src/i{i}.js:{i}:5)\n")),
            4 => out.push_str(&format!("10%\r60%\rdone {i}\n")),
            5 => out.push_str(&format!("warning: unused symbol s{i}\n")),
            6 => out.push_str(&format!("café {} é\n", "é".repeat(rng.below(40)))),
            7 => out.push_str(&format!("{}\n", "w".repeat(rng.below(6000)))),
            _ => out.push_str(&format!("record {:08x} ready\n", rng.next())),
        }
    }
    out
}

/// A unit label: a line number or range, then its metadata tokens.
fn label_numbers(label: &str) -> bool {
    !label.is_empty()
        && label
            .split('-')
            .all(|n| n.bytes().all(|b| b.is_ascii_digit()) && !n.is_empty())
}

/// Every label in a view resolves to the source line it names, and the text
/// beside it is exactly what a terminal would have shown for that line (or a
/// prefix of it when the line is marked truncated). A label that pointed
/// somewhere else would be a lie the reader cannot detect.
#[test]
fn every_label_resolves_to_the_line_it_names() {
    let (mut views, mut units) = (0usize, 0usize);
    for seed in 0..40u64 {
        let raw = generated_input(seed, 60 + (seed as usize % 400));
        if raw.len() <= 2048 {
            continue;
        }
        let dir = tempfile::tempdir().unwrap();
        let output =
            compress::automatic_decision(raw.as_bytes(), Some(dir.path().into()), None, Some(4096))
                .map(|(view, _)| view)
                .unwrap();
        let text = std::str::from_utf8(&output).unwrap();
        if text == raw {
            continue; // Passthrough keeps the original bytes; nothing to check.
        }
        assert_eq!(original(dir.path(), text), raw.as_bytes(), "seed {seed}");
        let source: Vec<String> = raw.split_inclusive('\n').map(terminal_view).collect();
        let mut block: Option<(usize, usize)> = None;
        for line in text.lines() {
            if line.starts_with("[scopelet ") {
                continue;
            }
            if let Some(rest) = line.strip_prefix(' ') {
                let (at, end) = block.expect("indented line outside a range block");
                assert!(at <= end, "seed {seed}: block overran its header");
                assert_eq!(source[at - 1], rest, "seed {seed}: block line {at}");
                block = Some((at + 1, end));
                continue;
            }
            let (numbers, body) = match line.split_once(' ') {
                Some((label, body)) => (label, Some(body)),
                None => (line, None),
            };
            assert!(label_numbers(numbers), "seed {seed}: unlabelled {line:?}");
            if body.is_none() {
                let (a, b) = numbers.split_once('-').expect("a block header is a range");
                block = Some((a.parse().unwrap(), b.parse().unwrap()));
                continue;
            }
            let mut shown = body.unwrap();
            let start: usize = numbers
                .split_once('-')
                .map_or(numbers, |(a, _)| a)
                .parse()
                .unwrap();
            // Strip the metadata tokens the notation may place before the text.
            let mut truncated = None;
            loop {
                let token = shown.split_once(' ').map_or(shown, |(t, _)| t);
                let counted = |t: &str, name: &str| {
                    t.strip_prefix(name)
                        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
                };
                if counted(token, "repeat=")
                    || counted(token, "similar=")
                    || counted(token, "last=")
                {
                    shown = shown.split_once(' ').unwrap().1;
                } else if token == "text_truncated" {
                    let rest = shown.split_once(' ').unwrap().1;
                    let (bytes, text) = rest.split_once(' ').unwrap();
                    truncated = Some(
                        bytes
                            .strip_prefix("bytes=")
                            .unwrap()
                            .parse::<usize>()
                            .unwrap(),
                    );
                    shown = text;
                    break;
                } else {
                    break;
                }
            }
            let full = &source[start - 1];
            if let Some(bytes) = truncated {
                assert!(full.starts_with(shown), "seed {seed}: line {start} prefix");
                assert!(bytes >= shown.len(), "seed {seed}: line {start} byte count");
                continue;
            }
            assert_eq!(*full, shown, "seed {seed}: line {start}");
            units += 1;
        }
        views += 1;
        assert!(
            block.is_none_or(|(at, end)| at == end + 1),
            "seed {seed}: block header promised lines that were not emitted"
        );
    }
    // A property test that checked nothing would also report success.
    assert!(views >= 35, "only {views} inputs reached the engine");
    assert!(units >= 600, "only {units} labels were resolved");
}

/// What a terminal leaves on screen for one source line: the same rule the
/// engine applies, restated independently so the test does not assert the
/// implementation against itself.
fn terminal_view(line: &str) -> String {
    let body = line.strip_suffix('\n').unwrap_or(line);
    let body = body.strip_suffix('\r').unwrap_or(body);
    let mut out = String::new();
    let mut chars = body.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\x1b' {
            out.push(c);
            continue;
        }
        match chars.peek() {
            Some('[') => {
                chars.next();
                while chars
                    .peek()
                    .is_some_and(|c| ('\u{30}'..='\u{3f}').contains(c))
                {
                    chars.next();
                }
                while chars
                    .peek()
                    .is_some_and(|c| ('\u{20}'..='\u{2f}').contains(c))
                {
                    chars.next();
                }
                if chars
                    .peek()
                    .is_some_and(|c| ('\u{40}'..='\u{7e}').contains(c))
                {
                    chars.next();
                }
            }
            Some(']') => {
                chars.next();
                while let Some(c) = chars.next() {
                    if c == '\u{7}' {
                        break;
                    }
                    if c == '\x1b' && chars.peek() == Some(&'\\') {
                        chars.next();
                        break;
                    }
                }
            }
            Some(&c) if ('\u{20}'..='\u{2f}').contains(&c) => {
                while chars
                    .peek()
                    .is_some_and(|c| ('\u{20}'..='\u{2f}').contains(c))
                {
                    chars.next();
                }
                if chars
                    .peek()
                    .is_some_and(|c| ('\u{30}'..='\u{7e}').contains(c))
                {
                    chars.next();
                }
            }
            Some(&c) if ('\u{40}'..='\u{5f}').contains(&c) => {
                chars.next();
            }
            _ => {}
        }
    }
    out.rsplit('\r')
        .find(|segment| !segment.is_empty())
        .unwrap_or("")
        .to_owned()
}

/// The displayed text of a unit line, after its label and metadata tokens.
fn shown_text(line: &str) -> Option<&str> {
    let (label, mut body) = line.split_once(' ')?;
    if !label_numbers(label) {
        return None;
    }
    while let Some((token, rest)) = body.split_once(' ') {
        if ["repeat=", "similar=", "last="]
            .iter()
            .any(|name| token.starts_with(name))
        {
            body = rest;
        } else {
            break;
        }
    }
    Some(body)
}

/// Reading source code is the common case that folding hurt: closing braces
/// and blank lines folded into one far-away `repeat=` unit, so no function
/// could be read whole. Trivial lines stay where they are, and the retained
/// code reads as contiguous blocks.
#[test]
fn a_code_read_keeps_its_braces_and_blank_lines_in_place() {
    let dir = tempfile::tempdir().unwrap();
    let raw = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/bench/fixtures/rust_large.txt"
    ))
    .unwrap();
    let text = compress(dir.path(), raw.as_bytes(), 4096);
    for line in text.lines().filter(|l| l.contains(" last=")) {
        let shown = shown_text(line).unwrap();
        assert!(
            shown.chars().filter(|c| !c.is_whitespace()).count() > 3,
            "trivial line folded away from its place: {line:?} in:\n{text}"
        );
    }
    assert!(
        text.contains("\n }\n"),
        "no closing brace in a block:\n{text}"
    );
    assert!(text.contains("\n \n"), "no blank line in a block:\n{text}");
    assert_eq!(original(dir.path(), &text), raw.as_bytes());

    // A trivial line between two retained diagnostic lines stays between them.
    let raw = format!(
        "{}error[E0425]: cannot find value `beta`\n   |\n12 |     let total = alpha + beta;\n   |\n{}",
        noise_lines(400),
        noise_lines(400)
    );
    let text = compress(dir.path(), raw.as_bytes(), 4096);
    assert!(
        text.contains(" error[E0425]: cannot find value `beta`\n    |\n 12 |     let total = alpha + beta;\n    |\n"),
        "{text}"
    );
}

/// The most common real shape: one failing test among hundreds of passes.
/// The failure's own detail is the reason the view exists, so it must survive
/// the passes, which fold into a single line.
#[test]
fn one_failure_among_hundreds_of_passes_keeps_its_detail() {
    let dir = tempfile::tempdir().unwrap();
    let mut raw = String::from("> app@1.4.2 test\n> jest --runInBand\n\n");
    for i in 0..240 {
        raw.push_str(&format!("PASS  src/modules/module{i}.test.js\n"));
    }
    raw.push_str(
        "FAIL  src/auth/session.test.js\n  \u{25cf} session \u{203a} refreshes an expiring token\n\n    expect(received).toBe(expected)\n\n    Expected: 1735689600\n    Received: 1735689599\n\n      at Object.<anonymous> (src/auth/session.test.js:42:31)\n",
    );
    for i in 240..480 {
        raw.push_str(&format!("PASS  src/modules/module{i}.test.js\n"));
    }
    raw.push_str("\nTest Suites: 1 failed, 480 passed, 481 total\nTests:       1 failed, 1327 passed, 1328 total\n");
    let text = compress(dir.path(), raw.as_bytes(), 4096);
    for expected in [
        "FAIL  src/auth/session.test.js\n",
        "Expected: 1735689600\n",
        "Received: 1735689599\n",
        "at Object.<anonymous> (src/auth/session.test.js:42:31)\n",
        "Test Suites: 1 failed, 480 passed, 481 total\n",
        "similar=480",
    ] {
        assert!(text.contains(expected), "{expected:?} missing in:\n{text}");
    }
    // Folding the passes is what leaves room for the failure.
    assert!(
        text.matches("PASS  src/modules").count() == 1,
        "passes were not folded:\n{text}"
    );
    assert!(text.len() < 1200, "{} bytes:\n{text}", text.len());
    assert_eq!(original(dir.path(), &text), raw.as_bytes());
}

/// Shapes agents actually run, beyond the synthetic fixtures: the evidence
/// that decides the outcome has to survive, and the noise around it has to
/// fold.
#[test]
fn real_tool_output_keeps_the_evidence_that_decides_the_outcome() {
    let mut cases: Vec<(&str, String, Vec<&str>)> = Vec::new();

    let mut cargo: String = (0..300)
        .map(|i| format!("   Compiling crate_{i} v0.{i}.1\n"))
        .collect();
    cargo.push_str("warning: unused variable: `ctx`\n --> src/handler.rs:88:9\n  |\n88 |     let ctx = build();\n  |         ^^^ help: prefix with underscore: `_ctx`\n\n");
    cargo.push_str("error[E0599]: no method named `finish` found for struct `Builder`\n   --> src/handler.rs:120:22\n    |\n120 |     let out = builder.finish();\n    |                      ^^^^^^ method not found in `Builder`\n\n");
    cargo.extend((300..420).map(|i| format!("   Compiling crate_{i} v0.{i}.1\n")));
    cargo.push_str(
        "error: could not compile `app` (bin \"app\") due to 1 previous error; 1 warning emitted\n",
    );
    cases.push((
        "cargo build",
        cargo,
        vec![
            "error[E0599]",
            "no method named `finish`",
            "--> src/handler.rs:120:22",
            "could not compile",
            "warning: unused variable",
        ],
    ));

    let mut tsc: Vec<String> = (0..400)
        .map(|i| format!("src/components/Widget{i}.tsx:{i}:5 - checked"))
        .collect();
    tsc.insert(
        200,
        "src/api/client.ts(45,7): error TS2322: Type 'string' is not assignable to type 'number'."
            .into(),
    );
    tsc.push("Found 1 error in src/api/client.ts:45".into());
    cases.push((
        "tsc",
        tsc.join("\n") + "\n",
        vec!["TS2322", "not assignable", "Found 1 error"],
    ));

    let mut pytest: String = (0..400)
        .map(|i| {
            format!(
                "tests/test_mod{i}.py::test_case_{i} PASSED                    [ {:2}%]\n",
                i / 5
            )
        })
        .collect();
    pytest.push_str("tests/test_auth.py::test_refresh FAILED                      [100%]\n\n=================================== FAILURES ===================================\n");
    pytest.push_str(">       assert token.expires_at == 1735689600\nE       assert 1735689599 == 1735689600\n\ntests/test_auth.py:42: AssertionError\n");
    pytest.push_str("FAILED tests/test_auth.py::test_refresh - assert 1735689599 == 1735689600\n======================== 1 failed, 400 passed in 12.4s =========================\n");
    cases.push((
        "pytest -v",
        pytest,
        vec![
            "1735689599 == 1735689600",
            "AssertionError",
            "1 failed, 400 passed",
        ],
    ));

    let mut diff = String::from(
        "diff --git a/src/auth.rs b/src/auth.rs\nindex 1a2b3c4..5d6e7f8 100644\n--- a/src/auth.rs\n+++ b/src/auth.rs\n@@ -40,7 +40,7 @@ impl Session {\n     fn is_expired(&self, now: u64) -> bool {\n-        self.expires_at > now\n+        self.expires_at >= now\n     }\n",
    );
    for f in 0..60 {
        diff.push_str(&format!("diff --git a/src/gen/mod{f}.rs b/src/gen/mod{f}.rs\nindex aaa{f}..bbb{f} 100644\n--- a/src/gen/mod{f}.rs\n+++ b/src/gen/mod{f}.rs\n@@ -1,3 +1,3 @@\n-pub const BUILD: u32 = 1;\n+pub const BUILD: u32 = 2;\n \n"));
    }
    cases.push((
        "git diff",
        diff,
        vec!["+        self.expires_at >= now", "a/src/auth.rs"],
    ));

    for (name, raw, facts) in cases {
        let dir = tempfile::tempdir().unwrap();
        let text = compress(dir.path(), raw.as_bytes(), 4096);
        for fact in &facts {
            assert!(text.contains(fact), "{name}: {fact:?} missing in:\n{text}");
        }
        // Half the budget or better, otherwise the noise was not folded.
        assert!(
            text.len() * 2 <= raw.len(),
            "{name}: {} bytes from {}",
            text.len(),
            raw.len()
        );
        assert_eq!(original(dir.path(), &text), raw.as_bytes(), "{name}");
    }
}

// Relevance anchors.

/// A line naming a term of the task is shown although nothing else ranks it:
/// the view depends on the anchors, the artifact does not.
#[test]
fn anchor_terms_rank_their_lines_into_the_view() {
    let dir = tempfile::tempdir().unwrap();
    let mut raw = distinct_lines(3000);
    let at = raw.match_indices('\n').nth(1499).unwrap().0 + 1;
    raw.insert_str(at, "bcde parse_header unit ready\n");
    let plain = anchored(dir.path(), &raw, None, &[]);
    assert!(!plain.contains("parse_header"), "{plain}");
    let focused = anchored(dir.path(), &raw, None, &["parse_header"]);
    assert!(
        focused.contains("\n1501 bcde parse_header unit ready\n"),
        "{focused}"
    );
    assert_eq!(short_id(&plain), short_id(&focused));
}

/// A line an anchor ranks up is relevant, not a diagnostic: it does not cap
/// the ordinary lines around it. Treated as one, a source read naming a
/// prompt term filled a quarter of its budget (1548 bytes of 4096 for a
/// 4836-byte read) and was compressed where it would otherwise stay exact.
#[test]
fn anchored_lines_do_not_cap_the_ordinary_lines_around_them() {
    let dir = tempfile::tempdir().unwrap();
    let raw: String = distinct_lines(240)
        .lines()
        .enumerate()
        .map(|(i, line)| {
            if i % 60 == 7 {
                format!("    let mode = Mode::Fast; // {line}\n")
            } else {
                format!("    let {line} = compute();\n")
            }
        })
        .collect();
    let plain = anchored(dir.path(), &raw, None, &[]);
    let focused = anchored(dir.path(), &raw, None, &["Mode"]);
    assert!(focused.contains("Mode::Fast"), "{focused}");
    assert!(
        focused.len() * 10 >= plain.len() * 9,
        "{} of {}: {focused}",
        focused.len(),
        plain.len()
    );
}

/// A term on every line takes at most a third of the budget: diagnostics and
/// the first and last lines keep their place.
#[test]
fn an_anchor_on_every_line_cannot_flood_the_view() {
    let dir = tempfile::tempdir().unwrap();
    let mut raw: String = distinct_lines(3000)
        .lines()
        .map(|l| format!("tick {l}\n"))
        .collect();
    let at = raw.match_indices('\n').nth(2099).unwrap().0 + 1;
    raw.insert_str(at, "error: replica 7 lost quorum\n");
    let text = anchored(dir.path(), &raw, None, &["tick"]);
    assert!(text.len() <= 4096, "{}", text.len());
    // Shown lines may sit in range blocks: `a-b`, then one per line.
    assert!(text.contains("error: replica 7 lost quorum\n"), "{text}");
    assert!(text.contains("tick a unit ready\n"), "{text}");
    assert!(text.contains("tick cjjj unit ready\n"), "{text}");
    let ticks = text.lines().filter(|l| l.contains("tick")).count();
    let plain = anchored(dir.path(), &raw, None, &[]);
    let plain_ticks = plain.lines().filter(|l| l.contains("tick")).count();
    // Anchored lines replace ordinary ones; they do not crowd out evidence.
    assert!(ticks >= plain_ticks, "{ticks} < {plain_ticks}");
}

/// A file read ranks no line as a diagnostic, but anchors still apply.
#[test]
fn anchors_apply_to_file_reads() {
    let dir = tempfile::tempdir().unwrap();
    let mut source = String::new();
    for (i, line) in distinct_lines(900).lines().enumerate() {
        let word = line.split(' ').next().unwrap();
        source.push_str(&format!(
            "fn {word}(x: u32) -> u32 {{\n    x.{word}()\n}}\n"
        ));
        if i == 450 {
            source.push_str("fn resolve_prefix(text: &str) -> bool {\n    text.len() >= 8\n}\n");
        }
    }
    let plain = anchored(dir.path(), &source, Some(Profile::FileRead), &[]);
    assert!(!plain.contains("resolve_prefix"), "{plain}");
    let focused = anchored(
        dir.path(),
        &source,
        Some(Profile::FileRead),
        &["resolve_prefix"],
    );
    assert!(
        focused.contains("fn resolve_prefix(text: &str) -> bool {"),
        "{focused}"
    );
}

/// Found on a real `rg -n 'fn ' src`: the search's own pattern is on every
/// line, so it singles nothing out and must not spend the anchored share
/// that the prompt's term needs.
#[test]
fn anchor_terms_on_most_lines_are_ignored() {
    let dir = tempfile::tempdir().unwrap();
    let names: Vec<String> = (0..30).map(|f| format!("src/m{}.rs", letters(f))).collect();
    let files: Vec<(&str, usize)> = names.iter().map(|n| (n.as_str(), 40)).collect();
    let mut raw = grep_output(&files);
    raw = raw.replacen(
        "src/mbd.rs:206:",
        "src/mbd.rs:206:    fn resolve_prefix() {} //",
        1,
    );
    let plain = anchored(dir.path(), &raw, Some(Profile::Search), &["let "]);
    assert!(!plain.contains("resolve_prefix"), "{plain}");
    let focused = anchored(
        dir.path(),
        &raw,
        Some(Profile::Search),
        &["let ", "resolve_prefix"],
    );
    assert!(focused.contains("resolve_prefix"), "{focused}");
}

fn cli(dir: &std::path::Path) -> assert_cmd::Command {
    let mut command = assert_cmd::Command::new(assert_cmd::cargo::cargo_bin!("scopelet"));
    command
        .env("SCOPELET_CONFIG_DIR", dir.join("config"))
        .env("SCOPELET_CACHE_DIR", dir.join("cache"));
    command
}

fn hook(dir: &std::path::Path, agent: &str, event: Value) -> Value {
    let out = cli(dir)
        .args(["hook", agent])
        .write_stdin(event.to_string())
        .output()
        .unwrap();
    assert!(out.status.success());
    serde_json::from_slice(&out.stdout).unwrap()
}

/// Prompt terms reach the view through the private session state, and the
/// command's own pattern through its arguments; neither is journaled.
#[test]
fn anchor_terms_come_from_the_prompt_and_the_command() {
    let dir = tempfile::tempdir().unwrap();
    let mut raw = distinct_lines(3000);
    let at = raw.match_indices('\n').nth(1499).unwrap().0 + 1;
    raw.insert_str(at, "bcde parse_header unit ready\n");
    let tool = |command: &str| json!({"hook_event_name":"PostToolUse","session_id":"a1","tool_name":"Bash","tool_input":{"command":command},"tool_response":{"stdout":raw,"stderr":"","interrupted":false,"isImage":false}});
    let view = |result: Value| -> String {
        result["hookSpecificOutput"]["updatedToolOutput"]["stdout"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    // A different session sees no prompt anchors yet.
    let before = view(hook(dir.path(), "claude", tool("npm run build")));
    assert!(!before.contains("parse_header"), "{before}");
    let prompt = json!({"hook_event_name":"UserPromptSubmit","session_id":"a2","prompt":"Why is `parse_header` slow?"});
    hook(dir.path(), "claude", prompt);
    let mut event = tool("npm run build");
    event["session_id"] = json!("a2");
    let after = view(hook(dir.path(), "claude", event));
    assert!(after.contains("bcde parse_header unit ready"), "{after}");
    // The command's search pattern anchors on its own.
    let mut search = tool("rg -n parse_header");
    search["session_id"] = json!("a3");
    let found = view(hook(dir.path(), "claude", search));
    assert!(found.contains("bcde parse_header unit ready"), "{found}");
    let journal = std::fs::read_dir(dir.path().join("cache/events"))
        .unwrap()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "jsonl"))
        .map(|e| std::fs::read_to_string(e.path()).unwrap())
        .collect::<String>();
    assert!(!journal.contains("parse_header"), "{journal}");
}

// Test runs.

fn test_view(dir: &std::path::Path, raw: &str) -> String {
    let output = compress::automatic_decision(
        raw.as_bytes(),
        Some(dir.to_path_buf()),
        Some(Profile::Tests),
        None,
    )
    .map(|(view, _)| view)
    .unwrap();
    String::from_utf8(output.into_owned()).unwrap()
}

/// The line right below the header, when it is the action line.
fn action_line(text: &str) -> Option<&str> {
    text.lines().nth(1).filter(|l| l.starts_with("failed="))
}

fn passes(count: usize) -> String {
    distinct_lines(count)
        .lines()
        .map(|l| format!("test {} ... ok\n", l.replace(' ', "_")))
        .collect()
}

/// A cargo run over several test binaries carries its totals below the
/// header (after the failure line), summed from every `test result:` line and
/// saying so: without it, live sessions trusted their own partial sum of the
/// results shown. Those lines are shown before ordinary ones and never fold
/// by their numbers, so the results in view add up to the totals. One
/// binary's result is its own total.
#[test]
fn cargo_totals_sum_every_test_binary() {
    let dir = tempfile::tempdir().unwrap();
    // Binary k runs 40 + k tests, so no two result lines are identical.
    let binary = |k: usize, failed: usize| {
        let mut out = format!(
            "     Running tests/t{k}.rs (target/debug/deps/t{k}-0123abcd)\n\nrunning {} tests\n{}",
            40 + k,
            passes(40 + k - failed)
        );
        if failed > 0 {
            out.push_str(&format!(
                "test t{k}::breaks ... FAILED\n\nfailures:\n\n---- t{k}::breaks stdout ----\nthread 't{k}::breaks' panicked at tests/t{k}.rs:9:5:\nboom\n\nfailures:\n    t{k}::breaks\n\n"
            ));
        }
        out.push_str(&format!(
            "test result: {}. {} passed; {failed} failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.01s\n\n",
            if failed > 0 { "FAILED" } else { "ok" },
            40 + k - failed
        ));
        out
    };
    let raw: String = (0..17).map(|k| binary(k, 0)).collect();
    let text = test_view(dir.path(), &raw);
    assert_eq!(
        text.lines().nth(1),
        Some(
            "totals runs=17 passed=816 failed=0 ignored=17 (every test result line, omitted ones included)"
        ),
        "{text}"
    );
    assert!(text.contains(" omitted="), "{text}");
    assert_eq!(text.matches("test result: ok. ").count(), 17, "{text}");
    assert!(
        !text
            .lines()
            .any(|l| l.contains(" similar=") && l.contains("test result:")),
        "{text}"
    );

    let raw: String = (0..17).map(|k| binary(k, usize::from(k == 9))).collect();
    let text = test_view(dir.path(), &raw);
    assert_eq!(
        action_line(&text),
        Some("failed=1: t9::breaks (tests/t9.rs:9)"),
        "{text}"
    );
    assert_eq!(
        text.lines().nth(2),
        Some(
            "totals runs=17 passed=815 failed=1 ignored=17 (every test result line, omitted ones included)"
        ),
        "{text}"
    );
    assert!(
        text.contains("test result: FAILED. 48 passed; 1 failed;"),
        "{text}"
    );
    assert!(text.contains("panicked at tests/t9.rs:9:5"), "{text}");

    let raw = binary(0, 0) + &passes(200);
    let text = test_view(dir.path(), &raw);
    assert!(!text.contains("totals "), "{text}");
}

/// The results of three hundred binaries that passed once took the whole
/// budget, and the view of a failed run did not say why it failed.
#[test]
fn passing_results_never_crowd_out_a_failure() {
    let dir = tempfile::tempdir().unwrap();
    let result = |verdict: &str, passed: usize, failed: usize, k: usize| {
        format!(
            "test result: {verdict}. {passed} passed; {failed} failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.{k:03}s\n\n"
        )
    };
    let raw: String = (0..300)
        .map(|k| {
            let running = format!(
                "     Running unittests src/lib.rs (target/debug/deps/crate_{}-0123abcd)\n\nrunning {} tests\n",
                letters(k),
                k % 9 + 2
            );
            let passing: String = (0..=k % 9)
                .map(|i| format!("test tests::case_{i} ... ok\n"))
                .collect();
            if k == 140 {
                format!(
                    "{running}{passing}test tests::closes ... FAILED\n\nfailures:\n\n---- tests::closes stdout ----\n\nthread 'tests::closes' panicked at crates/ledger/src/lib.rs:57:9:\nassertion `left == right` failed: ledger out of balance\n  left: 1041\n right: 1042\n\n\nfailures:\n    tests::closes\n\n{}",
                    result("FAILED", k % 9 + 1, 1, k)
                )
            } else {
                format!("{running}{passing}test tests::last ... ok\n\n{}", result("ok", k % 9 + 2, 0, k))
            }
        })
        .collect::<String>()
        + "error: test failed, to rerun pass `-p ledger --lib`\n";
    let text = test_view(dir.path(), &raw);
    for shown in [
        "test tests::closes ... FAILED\n",
        "panicked at crates/ledger/src/lib.rs:57:9:\n",
        "ledger out of balance\n",
        " left: 1041\n",
        "right: 1042\n",
        "test result: FAILED. 6 passed; 1 failed;",
        "error: test failed, to rerun pass `-p ledger --lib`\n",
    ] {
        assert!(text.contains(shown), "{shown:?} missing in:\n{text}");
    }
    // What room is left still goes to the results before any passing test.
    assert!(text.matches("test result: ok. ").count() >= 10, "{text}");
    assert!(text.len() <= 4096, "{}", text.len());
}

/// Each recognized runner's failures are named, with the location to open
/// first, right below the header.
#[test]
fn failures_of_each_runner_are_named_below_the_header() {
    let dir = tempfile::tempdir().unwrap();
    let cargo = format!(
        "running 600 tests\n{}failures:\n\n---- net::tests::parses_headers stdout ----\nthread 'net::tests::parses_headers' (4242) panicked at src/net.rs:88:5:\nassertion failed\n\n---- store::tests::evicts stdout ----\nthread 'store::tests::evicts' panicked at src/store.rs:12:9:\nleft != right\n\nfailures:\n    net::tests::parses_headers\n    store::tests::evicts\n\ntest result: FAILED. 598 passed; 2 failed\n",
        passes(600)
    );
    let pytest = format!(
        "{}=================================== FAILURES ===================================\n______________________________ test_login ______________________________\n\n    def test_login():\n>       assert login() == 1\n\napp/auth.py:40: in login\n    raise KeyError('user')\nE   KeyError: 'user'\n\napp/auth.py:41: KeyError\n=========================== short test summary info ============================\nFAILED tests/test_auth.py::test_login - KeyError: 'user'\n========= 1 failed, 600 passed in 3.2s =========\n",
        passes(600)
    );
    let jest = format!(
        "{}FAIL src/cart.test.ts\n  ● cart › totals › applies the discount\n\n    expect(received).toBe(expected)\n\n      at Object.<anonymous> (node_modules/expect/build/index.js:10:3)\n      at Object.<anonymous> (src/cart.test.ts:17:22)\n\nTests:       1 failed, 600 passed\n",
        passes(600)
    );
    let go = format!(
        "{}=== RUN   TestParse\n    parse_test.go:31: want 2, got 3\n--- FAIL: TestParse (0.00s)\nFAIL\nFAIL\texample.com/p\t0.1s\n",
        passes(600)
    );
    for (raw, expected) in [
        (
            &cargo,
            "failed=2: net::tests::parses_headers (src/net.rs:88), store::tests::evicts (src/store.rs:12)",
        ),
        (
            &pytest,
            "failed=1: tests/test_auth.py::test_login (app/auth.py:41)",
        ),
        (
            &jest,
            "failed=1: cart › totals › applies the discount (src/cart.test.ts:17)",
        ),
        (&go, "failed=1: TestParse (parse_test.go:31)"),
    ] {
        let text = test_view(dir.path(), raw);
        assert_eq!(action_line(&text), Some(expected), "{text}");
        assert!(text.len() <= 4096, "{}", text.len());
        assert_eq!(original(dir.path(), &text), raw.as_bytes());
    }
}

/// What a test prints is not jest's own `PASS file` line: it once named the
/// scope of the failures below, which were then counted twice.
#[test]
fn a_console_line_does_not_name_the_test_file_of_a_jest_failure() {
    let dir = tempfile::tempdir().unwrap();
    let failure = "  ● cart › applies the discount\n\n    expect(received).toBe(expected)\n\n      at Object.toBe (src/cart.test.ts:17:22)\n\n";
    let passing: String = (0..300)
        .map(|i| format!("PASS src/{}.test.ts (5.1 s)\n", letters(i)))
        .collect();
    for printed in [
        "      PASS health check",
        "PASS health check",
        "FAIL to connect",
    ] {
        // Past twenty files jest prints every failure again.
        let raw = format!(
            "{passing}FAIL src/cart.test.ts\n  ● Console\n\n    console.log\n{printed}\n\n      at log (src/cart.ts:3:9)\n\n{failure}Summary of all failing tests\nFAIL src/cart.test.ts\n{failure}Tests: 1 failed, 300 passed\n"
        );
        let text = anchored(dir.path(), &raw, Some(Profile::Tests), &[]);
        assert!(
            text.contains("\nfailed=1: cart › applies the discount (src/cart.test.ts:17)\n"),
            "{printed:?}: {text}"
        );
    }
}

/// Every crate has a `tests::it_works`, every jest file that cannot be parsed
/// reports the same title: failures of one name in two binaries, files or
/// packages are two failures. The line said `failed=1` above a summary
/// counting two, and named one of the places to look.
#[test]
fn failures_that_share_a_name_are_counted_and_located_apart() {
    let dir = tempfile::tempdir().unwrap();
    let cargo = |krate: &str| {
        format!(
            "running 201 tests\n{}failures:\n\n---- tests::it_works stdout ----\nthread 'tests::it_works' panicked at crates/{krate}/src/lib.rs:9:5:\nassertion failed\n\nfailures:\n    tests::it_works\n\ntest result: FAILED. 200 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out\n",
            passes(200)
        )
    };
    let section = |title: &str, at: &str| {
        format!(
            "______________________________ {title} ______________________________\n\n>       assert 1 == 2\nE       assert 1 == 2\n\n{at}: AssertionError\n"
        )
    };
    let pytest = format!(
        "{}{}{}{}=========================== short test summary info ============================\nFAILED tests/test_a.py::test_x[foo bar] - assert [1] == [2]\nFAILED tests/test_a.py::test_y - assert 1 == 2\nFAILED tests/test_b.py::test_y - assert 1 == 2\n========= 3 failed, 600 passed in 3.2s =========\n",
        passes(600),
        section("test_x[foo bar]", "tests/test_a.py:12"),
        section("test_y", "tests/test_a.py:20"),
        section("test_y", "tests/test_b.py:30"),
    );
    // Two classes of a file may each have a test of the same name too.
    let classes = format!(
        "{}{}{}{}{}=========================== short test summary info ============================\nFAILED a.py::TestA::test_x - assert 1 == 2\nFAILED a.py::TestB::test_x - assert 1 == 2\nFAILED a.py::TestB::test_x[a::b.c] - assert 1 == 2\nFAILED a.py::test_x - assert 1 == 2\n========= 4 failed, 600 passed in 3.2s =========\n",
        passes(600),
        section("TestA.test_x", "a.py:10"),
        section("TestB.test_x", "a.py:20"),
        section("TestB.test_x[a::b.c]", "a.py:25"),
        section("test_x", "a.py:30"),
    );
    let suite = |file: &str| {
        format!(
            "FAIL {file} (5.1 s)\n  \u{25cf} Test suite failed to run\n\n    SyntaxError: Unexpected token\n\n      at Object.<anonymous> ({file}:1:1)\n\n"
        )
    };
    let suites = suite("src/a.test.js") + &suite("src/b.test.js");
    // Past twenty files jest prints every failure again: still two.
    let jest = format!(
        "{}{suites}Summary of all failing tests\n{suites}Test Suites: 2 failed, 200 passed\n",
        passes(600)
    );
    let vitest = format!(
        "{} FAIL  |web| src/a.test.ts [ src/a.test.ts ]\nError: Cannot find module\n \u{276f} src/a.test.ts:1:1\n\n FAIL  |web| src/b.test.ts > b > adds\nAssertionError: no\n \u{276f} src/b.test.ts:7:3\n",
        passes(600)
    );
    let go = |package: &str| {
        format!(
            "--- FAIL: TestNew (0.00s)\n    {package}_test.go:9: boom\nFAIL\nFAIL\texample.com/{package}\t0.1s\n"
        )
    };
    for (raw, expected) in [
        (
            cargo("a") + &cargo("b"),
            "failed=2: tests::it_works (crates/a/src/lib.rs:9), tests::it_works (crates/b/src/lib.rs:9)",
        ),
        (
            pytest,
            "failed=3: tests/test_a.py::test_x[foo bar] (tests/test_a.py:12), tests/test_a.py::test_y (tests/test_a.py:20), tests/test_b.py::test_y (tests/test_b.py:30)",
        ),
        (
            classes,
            "failed=4: a.py::TestA::test_x (a.py:10), a.py::TestB::test_x (a.py:20), a.py::TestB::test_x[a::b.c] (a.py:25), a.py::test_x (a.py:30)",
        ),
        (
            jest,
            "failed=2: Test suite failed to run (src/a.test.js:1), Test suite failed to run (src/b.test.js:1)",
        ),
        (
            vitest,
            "failed=2: |web| src/a.test.ts (src/a.test.ts:1), |web| src/b.test.ts > b > adds (src/b.test.ts:7)",
        ),
        (
            passes(600) + &go("a") + &go("b"),
            "failed=2: TestNew (a_test.go:9), TestNew (b_test.go:9)",
        ),
    ] {
        let text = test_view(dir.path(), &raw);
        assert_eq!(action_line(&text), Some(expected), "{text}");
        assert_eq!(original(dir.path(), &text), raw.as_bytes());
    }
}

/// Runs in which nothing failed, printing what a failure looks like: the
/// blocks `cargo test -- --show-output` prints for the tests that passed,
/// jest's warnings and open handles, log lines a pytest test wrote, and what
/// tests print themselves. Shapes captured from the runners.
fn passing_runs_that_look_like_failures() -> Vec<(&'static str, String)> {
    let case = |i: usize| format!("tests::{}", letters(i));
    let cargo = format!(
        "running 60 tests\n{}\nsuccesses:\n\n{}\nsuccesses:\n{}\ntest result: ok. 60 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.31s\n",
        (0..60)
            .map(|i| format!("test {} ... ok\n", case(i)))
            .collect::<String>(),
        (0..60)
            .map(|i| format!("---- {0} stdout ----\nthread '{0}' panicked at src/lib.rs:9:5:\nexpected\nTypeError: logged\n\n", case(i)))
            .collect::<String>(),
        (0..60).map(|i| format!("    {}\n", case(i))).collect::<String>(),
    );
    let files: String = (0..200)
        .map(|i| format!("PASS src/{}.test.js\n", letters(i)))
        .collect();
    let totals = "Test Suites: 200 passed, 200 total\nTests:       964 passed, 964 total\nSnapshots:   0 total\nTime:        9.1 s\nRan all test suites.\n";
    let jest = format!(
        "\u{25cf} Deprecation Warning:\n\n  Option \"testURL\" was replaced by passing the URL via \"testEnvironmentOptions.url\".\n\n{files}  \u{25cf} Cannot log after tests are done. Did you forget to wait for something async in your test?\n\n{totals}\nJest has detected the following 1 open handle potentially keeping Jest from exiting:\n\n  \u{25cf}  TCPSERVERWRAP\n\n      at listen (src/server.js:4:3)\n"
    );
    let pytest = format!(
        "============================= test session starts ==============================\ncollected 400 items\n\n{}\n------------------------------ live log teardown -------------------------------\n{}ERROR shutdown_hook\nERROR tests/test_a.py::test_logged - printed by a test\n\n============================= 400 passed in 3.21s ==============================\n",
        (0..400)
            .map(|i| format!("tests/test_{}.py::test_case PASSED\n", letters(i)))
            .collect::<String>(),
        (0..6)
            .map(|i| format!("ERROR app.db - connection pool closed while {i} queries pending\n"))
            .collect::<String>(),
    );
    let vitest = format!(
        " RUN  v4.1.0 /work\n\n{} \u{2713} src/a.test.ts (30 tests) 4ms\nstdout | src/b.test.ts > adds\n FAIL  src/b.test.ts > adds\n\n Test Files  30 passed (30)\n      Tests  900 passed (900)\n   Start at  10:00:00\n",
        passes(300)
    );
    let go = format!(
        "=== RUN   TestPrinted\n--- FAIL: TestFake (0.00s)\n--- PASS: TestPrinted (0.00s)\n{}PASS\nok  \texample.com/ledger\t0.21s\n",
        passes(300)
    );
    // Another program's bullets are no runner's.
    let bullets = format!(
        "{}\u{25cf} unit-tests.service - Unit tests\n   Loaded: loaded\nall objects built\n",
        passes(300)
    );
    vec![
        ("cargo", cargo),
        ("jest", jest),
        ("pytest", pytest),
        ("vitest", vitest),
        ("go", go),
        ("bullets", bullets),
    ]
}

/// `failed=N` above a run that passed sends its reader after a failure that
/// does not exist: 60 of them for `cargo test -- --show-output`.
#[test]
fn a_passing_run_names_no_failure_whatever_it_prints() {
    let dir = tempfile::tempdir().unwrap();
    for (name, raw) in passing_runs_that_look_like_failures() {
        let text = test_view(dir.path(), &raw);
        assert_eq!(action_line(&text), None, "{name}: {text}");
        assert_eq!(compress::failure_signature(&raw), None, "{name}");
        // Cut before its totals, a run gives no other evidence of a failure.
        if name != "go" && name != "vitest" {
            let cut = raw.rfind("passed").map_or(raw.len(), |i| {
                raw[..i].rfind('\n').map_or(raw.len(), |i| i + 1)
            });
            let cut = raw[..cut]
                .replace("ERROR tests/", "ERROR logged/")
                .replace(".py::", " ");
            let text = test_view(dir.path(), &cut);
            assert_eq!(action_line(&text), None, "{name}, cut: {text}");
        }
    }
}

/// The same noise around a real failure: the runner's count is the one shown
/// and the failure it names comes first.
#[test]
fn the_count_of_failures_is_the_one_the_runner_printed() {
    let dir = tempfile::tempdir().unwrap();
    let cargo = format!(
        "running 202 tests\n{}test tests::closes ... FAILED\n\nsuccesses:\n\n---- tests::opens stdout ----\nopened\n\n\nsuccesses:\n    tests::opens\n\nfailures:\n\n---- tests::closes stdout ----\n\nthread 'tests::closes' panicked at src/lib.rs:57:9:\nledger out of balance\n\n\nfailures:\n    tests::closes\n\ntest result: FAILED. 201 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.02s\n",
        passes(200)
    );
    // `--nocapture` leaves no block: the runner still lists the name.
    let bare = format!(
        "running 201 tests\n{}thread 'tests::closes' panicked at src/lib.rs:57:9:\nledger out of balance\ntest tests::closes ... FAILED\n\nfailures:\n\nfailures:\n    tests::closes\n\ntest result: FAILED. 200 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.02s\n",
        passes(200)
    );
    let pytest = format!(
        "{}ERROR app.db - connection pool closed\nERROR app.db - connection pool closed again\n=========================== short test summary info ============================\nFAILED tests/test_a.py::test_x - assert 1 == 2\nERROR tests/test_b.py::test_db - RuntimeError: no database\n==================== 1 failed, 600 passed, 1 error in 3.21s ====================\n",
        passes(600)
    );
    let jest = format!(
        "{}FAIL src/cart.test.js\n  \u{25cf} Console\n\n    console.log\n      \u{25cf} printed by the test\n\n  \u{25cf} cart \u{203a} totals\n\n      at Object.toBe (src/cart.test.js:17:22)\n\n  \u{25cf} Cannot log after tests are done.\n\nTest Suites: 1 failed, 1 total\nTests:       1 failed, 600 passed, 601 total\n",
        passes(600)
    );
    let vitest = format!(
        " RUN  v4.1.0 /work\n\n{} FAIL  src/b.test.ts > printed\n\n\u{23af}\u{23af}\u{23af} Failed Suites 1 \u{23af}\u{23af}\u{23af}\n\n FAIL  src/c.test.ts [ src/c.test.ts ]\nError: Cannot find module\n \u{276f} src/c.test.ts:1:1\n\n\u{23af}\u{23af}\u{23af} Failed Tests 1 \u{23af}\u{23af}\u{23af}\n\n FAIL  src/b.test.ts > adds\nAssertionError: no\n \u{276f} src/b.test.ts:7:3\n\n Test Files  2 failed | 30 passed (32)\n      Tests  1 failed | 900 passed (901)\n",
        passes(600)
    );
    // Two packages: the one that passed printed a failure of its own.
    let go = format!(
        "{}--- FAIL: TestFake (0.00s)\nok  \texample.com/a\t0.1s\n--- FAIL: TestNew (0.00s)\n    new_test.go:9: boom\nFAIL\nFAIL\texample.com/b\t0.1s\n",
        passes(600)
    );
    for (raw, expected) in [
        (cargo, "failed=1: tests::closes (src/lib.rs:57)"),
        (bare, "failed=1: tests::closes"),
        (
            pytest,
            "failed=2: tests/test_a.py::test_x, tests/test_b.py::test_db",
        ),
        (jest, "failed=1: cart \u{203a} totals (src/cart.test.js:17)"),
        (
            vitest,
            "failed=2: src/c.test.ts (src/c.test.ts:1), src/b.test.ts > adds (src/b.test.ts:7)",
        ),
        (go, "failed=1: TestNew (new_test.go:9)"),
    ] {
        let text = test_view(dir.path(), &raw);
        assert_eq!(action_line(&text), Some(expected), "{text}");
        assert!(compress::failure_signature(&raw).is_some(), "{raw}");
    }
    // A count larger than the names it comes with is not rounded down.
    let cut = format!(
        "{}FAILED tests/test_a.py::test_x - assert 1 == 2\n============ 7 failed, 600 passed in 3.21s ============\n",
        passes(600)
    );
    let text = test_view(dir.path(), &cut);
    assert_eq!(
        action_line(&text),
        Some("failed=7: tests/test_a.py::test_x, +6"),
        "{text}"
    );
}

/// Totals that count no failure, printed by a test or by the command after:
/// what only a failed run prints stands above them, and it is right.
#[test]
fn totals_of_another_run_never_clear_a_failure() {
    let dir = tempfile::tempdir().unwrap();
    let ok = "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s\n";
    let nested = format!("running 1 test\ntest inner::works ... ok\n\n{ok}\n");
    let nested_failure = "running 1 test\ntest inner::fails ... FAILED\n\nfailures:\n\n---- inner::fails stdout ----\ninner\n\n\nfailures:\n    inner::fails\n\ntest result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s\n\n";
    // Each failed test with what it printed, and the list and result unless
    // the output was cut before them.
    let cargo = |tests: &[(&str, &str)], cut: bool| {
        let n = tests.len();
        let flagged: String = tests
            .iter()
            .map(|(name, _)| format!("test {name} ... FAILED\n"))
            .collect();
        let blocks: String = tests
            .iter()
            .enumerate()
            .map(|(i, (name, printed))| format!("---- {name} stdout ----\n{printed}\nthread '{name}' (71) panicked at src/lib.rs:{}:5:\nboom\n\n", i + 20))
            .collect();
        let names: String = tests
            .iter()
            .map(|(name, _)| format!("    {name}\n"))
            .collect();
        let end = if cut {
            String::new()
        } else {
            format!(
                "\nfailures:\n{names}\ntest result: FAILED. 200 passed; {n} failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.02s\n"
            )
        };
        format!(
            "running {} tests\n{}{flagged}\nfailures:\n\n{blocks}{end}",
            200 + n,
            passes(200)
        )
    };
    let both = "failed=2: tests::a (src/lib.rs:20), tests::b (src/lib.rs:21)";
    let jest = |printed: &str| {
        let files = |from: usize| -> String {
            (from..from + 100)
                .map(|i| format!("PASS src/{}.test.js\n", letters(i)))
                .collect()
        };
        format!(
            "{}FAIL src/cart.test.js\n  \u{25cf} cart \u{203a} totals\n\n      at Object.toBe (src/cart.test.js:17:22)\n\n{printed}{}\nTest Suites: 1 failed, 200 passed, 201 total\nTests:       1 failed, 600 passed, 601 total\n",
            files(0),
            files(100)
        )
    };
    let cart = "failed=1: cart \u{203a} totals (src/cart.test.js:17)";
    let go = |end: &str| {
        format!(
            "{}=== RUN   TestA\n    x_test.go:10: got 1, want 2\n--- FAIL: TestA (0.00s)\n{end}",
            passes(600)
        )
    };
    let test_a = "failed=1: TestA (x_test.go:10)";
    let vitest = format!(
        " RUN  v4.1.0 /work\n\n{}\u{23af}\u{23af}\u{23af} Failed Tests 1 \u{23af}\u{23af}\u{23af}\n\n FAIL  src/b.test.ts > adds\nAssertionError: no\n \u{276f} src/b.test.ts:7:3\n\n Test Files  30 passed (30)\n      Tests  90 passed (90)\n",
        passes(600)
    );
    for (case, raw, expected) in [
        (
            "a failed test ran a suite that passed",
            cargo(&[("tests::a", &nested)], false),
            "failed=1: tests::a (src/lib.rs:20)",
        ),
        (
            "a failed test ran a suite that failed",
            cargo(&[("tests::a", nested_failure), ("tests::b", "")], false),
            // The panic below the inner failure is not located for sure.
            "failed=2: tests::a, tests::b (src/lib.rs:21)",
        ),
        (
            "a failed test printed a result, cut",
            cargo(&[("tests::a", ""), ("tests::b", ok)], true),
            both,
        ),
        (
            "a failed test printed a heading, cut",
            cargo(
                &[("tests::a", "successes:\n    none yet"), ("tests::b", "")],
                true,
            ),
            both,
        ),
        (
            "pytest, totals inside the summary",
            format!(
                "{}=========================== short test summary info ============================\nFAILED tests/test_a.py::test_x - assert 1 == 2\n3 passed in 0.02s\n==================== 1 failed, 600 passed in 3.21s ====================\n",
                passes(600)
            ),
            "failed=1: tests/test_a.py::test_x",
        ),
        (
            "jest, a child run",
            jest(
                "PASS fixtures/inner.test.js\n\nTest Suites: 1 passed, 1 total\nTests:       2 passed, 2 total\n",
            ),
            cart,
        ),
        (
            "jest, a log line",
            jest("Tests: 0 failed, 12 passed (smoke report of the staging deploy)\n"),
            cart,
        ),
        (
            "vitest, another run",
            vitest,
            "failed=1: src/b.test.ts > adds (src/b.test.ts:7)",
        ),
        ("go, a log line", go("FAIL\nsmoke check:\nPASS\n"), test_a),
        (
            "go, a second binary",
            go("FAIL\n=== RUN   TestB\n--- PASS: TestB (0.00s)\nPASS\n"),
            test_a,
        ),
        (
            "go, a package after a binary",
            go("FAIL\nok  \texample.com/b\t0.1s\n"),
            test_a,
        ),
        (
            "go, a second binary after a panic",
            go("panic: boom [recovered]\n\n=== RUN   TestB\n--- PASS: TestB (0.00s)\nPASS\n"),
            test_a,
        ),
    ] {
        let text = test_view(dir.path(), &raw);
        assert_eq!(action_line(&text), Some(expected), "{case}: {text}");
        assert!(compress::failure_signature(&raw).is_some(), "{case}");
    }
}

/// Five failures are named and the rest counted; output no runner format
/// matches gets no line rather than a guess, and only test views get one.
#[test]
fn failures_beyond_five_are_counted_and_unknown_formats_get_no_line() {
    let dir = tempfile::tempdir().unwrap();
    let many: String = (0..8)
        .map(|i| {
            format!(
                "=== RUN   TestCase{i}\n    case_test.go:{}: boom\n--- FAIL: TestCase{i} (0.00s)\n",
                10 + i
            )
        })
        .collect();
    let raw = format!("{}{many}FAIL\n", passes(600));
    let text = test_view(dir.path(), &raw);
    let line = action_line(&text).unwrap();
    assert!(
        line.starts_with("failed=8: TestCase0 (case_test.go:10), "),
        "{line}"
    );
    assert!(line.ends_with("TestCase4 (case_test.go:14), +3"), "{line}");

    let unknown = format!("{}error: something odd happened\n", passes(600));
    let text = test_view(dir.path(), &unknown);
    assert_eq!(action_line(&text), None, "{text}");

    let search = compress::automatic_decision(
        raw.as_bytes(),
        Some(dir.path().into()),
        Some(Profile::Search),
        None,
    )
    .map(|(view, _)| view)
    .unwrap();
    assert!(!String::from_utf8_lossy(&search).contains("failed=8"));
}

/// Found on a real `go test -v`: a panicking test points at the crash site,
/// not at the Go toolchain's `testing.go`.
#[test]
fn failures_of_a_go_panic_point_outside_the_toolchain() {
    let dir = tempfile::tempdir().unwrap();
    let raw = format!(
        "{}=== RUN   TestRotate\n--- FAIL: TestRotate (0.00s)\npanic: runtime error: invalid memory address or nil pointer dereference [recovered, repanicked]\n\ngoroutine 95 [running]:\ntesting.tRunner.func1.2({{0x1, 0x2}})\n\t/opt/homebrew/Cellar/go/1.27.2/libexec/src/testing/testing.go:2125 +0x1a0\npanic({{0x1, 0x2}})\n\t/opt/homebrew/Cellar/go/1.27.2/libexec/src/runtime/panic.go:859 +0x120\nexample.com/gmod.(*S).Get(...)\n\t/work/gmod/calc.go:7\nexample.com/gmod.TestRotate(0x5?)\n\t/work/gmod/calc_test.go:72 +0x8\nFAIL\texample.com/gmod\t0.007s\nFAIL\n",
        passes(600)
    );
    let text = test_view(dir.path(), &raw);
    assert_eq!(
        action_line(&text),
        Some("failed=1: TestRotate (/work/gmod/calc.go:7)"),
        "{text}"
    );
}

/// Captured from `go test -v` (Go 1.27) on tests that call `t.Parallel()`:
/// every `=== RUN` comes first, and each test's log is streamed later under
/// the `=== CONT` or `=== NAME` line that names it. A failure's location is
/// its own log line, not the first one printed after its `=== RUN`, which
/// sent `TestAlpha` and `TestBeta` to another test's line 28.
#[test]
fn failures_of_parallel_go_tests_point_at_their_own_log_line() {
    let dir = tempfile::tempdir().unwrap();
    let verbose = "=== RUN   TestAlpha\n=== PAUSE TestAlpha\n=== RUN   TestBeta\n=== PAUSE TestBeta\n=== RUN   TestGamma\n=== PAUSE TestGamma\n=== RUN   TestGroup\n=== RUN   TestGroup/inner\n    par_test.go:28: inner got 5\n--- FAIL: TestGroup (0.00s)\n    --- FAIL: TestGroup/inner (0.00s)\n=== RUN   TestSerial\n    par_test.go:33: serial got 6\n--- FAIL: TestSerial (0.00s)\n=== CONT  TestAlpha\n=== CONT  TestGamma\n    par_test.go:23: gamma is fine\n--- PASS: TestGamma (0.00s)\n=== CONT  TestBeta\n    par_test.go:16: beta starts\n    par_test.go:18: beta got 3, want 4\n--- FAIL: TestBeta (0.01s)\n=== NAME  TestAlpha\n    par_test.go:11: alpha got 1, want 2\n--- FAIL: TestAlpha (0.03s)\nFAIL\nFAIL\texample.com/gopar\t0.040s\nFAIL\n";
    let text = test_view(dir.path(), &format!("{}{verbose}", passes(600)));
    assert_eq!(
        action_line(&text),
        Some(
            "failed=5: TestGroup (par_test.go:28), TestGroup/inner (par_test.go:28), TestSerial (par_test.go:33), TestBeta (par_test.go:16), TestAlpha (par_test.go:11)"
        ),
        "{text}"
    );
    // Without `-v` the same run logs each failure below its own line, and a
    // parent is located by its failed subtest, as it is above.
    let quiet = "--- FAIL: TestGroup (0.00s)\n    --- FAIL: TestGroup/inner (0.00s)\n        par_test.go:28: inner got 5\n--- FAIL: TestSerial (0.00s)\n    par_test.go:33: serial got 6\n--- FAIL: TestBeta (0.01s)\n    par_test.go:16: beta starts\n    par_test.go:18: beta got 3, want 4\n--- FAIL: TestAlpha (0.03s)\n    par_test.go:11: alpha got 1, want 2\nFAIL\nFAIL\texample.com/gopar\t0.040s\nFAIL\n";
    let text = test_view(dir.path(), &format!("{}{quiet}", passes(600)));
    assert_eq!(
        action_line(&text),
        Some(
            "failed=5: TestGroup (par_test.go:28), TestGroup/inner (par_test.go:28), TestSerial (par_test.go:33), TestBeta (par_test.go:16), TestAlpha (par_test.go:11)"
        ),
        "{text}"
    );
    // A rerun (`-count=2`) is located by the lines of its latest run, and a
    // failure that logged nothing gets no location rather than a neighbour's.
    let rerun = "=== RUN   TestFlaky\n    flaky_test.go:9: first try\n--- PASS: TestFlaky (0.00s)\n=== RUN   TestOther\n    other_test.go:3: fine\n--- PASS: TestOther (0.00s)\n=== RUN   TestSteady\n--- FAIL: TestSteady (0.00s)\n=== RUN   TestFlaky\n    flaky_test.go:14: second try\n--- FAIL: TestFlaky (0.00s)\nFAIL\n";
    let text = test_view(dir.path(), &format!("{}{rerun}", passes(600)));
    assert_eq!(
        action_line(&text),
        Some("failed=2: TestSteady, TestFlaky (flaky_test.go:14)"),
        "{text}"
    );
}

/// A failure line too long for a small budget is left out
/// instead of making the view fail back to the raw output.
#[test]
fn failures_never_starve_a_small_budget() {
    let dir = tempfile::tempdir().unwrap();
    let long = |k: usize| {
        format!(
            "tests::{}_{}",
            "very_long_module_name_é".repeat(5),
            letters(k)
        )
    };
    let mut raw = format!("running 600 tests\n{}failures:\n\n", passes(600));
    for k in 0..6 {
        raw.push_str(&format!(
            "---- {0} stdout ----\nthread '{0}' panicked at src/lib.rs:{1}:5:\nboom\n\n",
            long(k),
            10 + k
        ));
    }
    raw.push_str("test result: FAILED. 594 passed; 6 failed\n");
    let output = compress::automatic_decision(
        raw.as_bytes(),
        Some(dir.path().into()),
        Some(Profile::Tests),
        Some(1024),
    )
    .map(|(view, _)| view)
    .unwrap();
    assert!(output.len() <= 1024, "{} bytes", output.len());
    assert!(output.starts_with(b"[scopelet v5 "));
    let text = String::from_utf8(output.into_owned()).unwrap();
    assert_eq!(action_line(&text), None, "{text}");
    // At the profile's own budget the line fits and is shown.
    assert!(action_line(&test_view(dir.path(), &raw)).is_some());
}

// Searches.

/// `grep -n` output: `path:N:text` lines, each with a distinct word so no
/// template folds them.
fn grep_output(files: &[(&str, usize)]) -> String {
    let words: Vec<String> = (0..2000).map(letters).collect();
    let mut out = String::new();
    let mut w = 0;
    for (path, count) in files {
        for k in 0..*count {
            out.push_str(&format!(
                "{path}:{}:    let {} = 1;\n",
                10 + k * 7,
                words[w]
            ));
            w += 1;
        }
    }
    out
}

/// Consecutive matches of one file are shown under one `file=` header with
/// their own `N:text`. A search that fits is shown whole; one that does not
/// shows every file's first five matches (first, last, anchored, earliest)
/// before any file's others, and a file's first block counts what it hides.
#[test]
fn search_results_are_grouped_by_file_with_five_matches_each() {
    let dir = tempfile::tempdir().unwrap();
    let small = grep_output(&[("src/alpha.rs", 100), ("src/beta.rs", 40)]);
    let text = anchored(dir.path(), &small, Some(Profile::Search), &[]);
    assert!(first_line(&text).ends_with(" complete]\n"), "{text}");
    assert!(
        text.contains("\n1-100 file=src/alpha.rs\n 10:    let a = 1;\n"),
        "{text}"
    );
    assert!(text.contains(" 703:    let jj = 1;\n"), "{text}");
    assert!(
        text.contains("\n101-140 file=src/beta.rs\n 10:    let baa = 1;\n"),
        "{text}"
    );
    assert!(!text.contains("more="), "{text}");
    assert!(!text.contains("input:"), "{text}");
    assert_eq!(original(dir.path(), &text), small.as_bytes());

    let names: Vec<String> = (0..30).map(|f| format!("src/m{}.rs", letters(f))).collect();
    let files: Vec<(&str, usize)> = names.iter().map(|n| (n.as_str(), 40)).collect();
    let raw = grep_output(&files);
    let words: Vec<String> = (0..2000).map(letters).collect();
    // Match k of file f declares words[40 f + k] on line 10 + 7k.
    let line = |f: usize, k: usize| format!(" {}:    let {} = 1;\n", 10 + k * 7, words[40 * f + k]);
    let view = |anchors: &[&str]| anchored(dir.path(), &raw, Some(Profile::Search), anchors);
    let text = view(&[]);
    assert!(text.len() <= 8192, "{}", text.len());
    assert!(!first_line(&text).ends_with(" complete]\n"), "{text}");
    for (f, name) in names.iter().enumerate() {
        assert!(text.contains(&format!("file={name}")), "{name}: {text}");
        for k in [0, 1, 2, 39] {
            let shown = text.contains(&line(f, k))
                || text.contains(&format!("{name}:{}", &line(f, k)[1..]));
            assert!(shown, "{name} match {k}: {text}");
        }
    }
    assert!(text.contains(" more="), "{text}");
    let middle = format!("let {} = 1;", words[40 * 15 + 20]);
    assert!(!text.contains(&middle), "{text}");
    let focused = view(&[&middle]);
    assert!(focused.contains(&middle), "{focused}");
    assert_eq!(short_id(&focused), short_id(&text));
    assert_eq!(original(dir.path(), &text), raw.as_bytes());
}

/// Context lines (`path-N-text`) join their file's block; a context line
/// whose run holds no shown match is not shown either.
#[test]
fn search_context_lines_stay_with_their_matches() {
    let dir = tempfile::tempdir().unwrap();
    let words: Vec<String> = (0..3000).map(letters).collect();
    let mut raw = String::new();
    for f in 0..200 {
        let path = format!("src/{}.rs", words[f]);
        raw.push_str(&format!(
            "{path}-9-    // {} before\n{path}:10:    call_{}();\n{path}-11-    // {} after\n--\n",
            words[1000 + f],
            words[2000 + f],
            words[1500 + f]
        ));
    }
    let text = anchored(dir.path(), &raw, Some(Profile::Search), &[]);
    assert!(
        text.contains("\n1-3 file=src/a.rs\n 9-    // baaa before\n 10:    call_caaa();\n 11-    // bfaa after\n"),
        "{text}"
    );
    assert_eq!(original(dir.path(), &text), raw.as_bytes());
}

// Diffs.

/// One file of a unified diff: header, one hunk, and its body lines.
fn diff_file(path: &str, body: &[String]) -> String {
    let mut out = format!(
        "diff --git a/{path} b/{path}\nindex 1a2b3c4..5d6e7f8 100644\n--- a/{path}\n+++ b/{path}\n@@ -1,{0} +1,{0} @@\n",
        body.len()
    );
    for line in body {
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// A unified diff is read file by file: every file and hunk header keeps its
/// place, changed lines outrank context, context never folds away from its
/// hunk, and code that mentions `error` is a change, not a diagnostic.
#[test]
fn unified_diffs_keep_file_headers_and_changes_in_place() {
    let dir = tempfile::tempdir().unwrap();
    let mut raw = String::new();
    for f in 0..12 {
        raw.push_str(&format!(
            "diff --git a/src/m{f}.rs b/src/m{f}.rs\nindex 1a2b3c{f}..4d5e6f{f} 100644\n--- a/src/m{f}.rs\n+++ b/src/m{f}.rs\n@@ -{0},7 +{0},7 @@ fn run() {{\n     let a = 1;\n     let b = 2;\n-    return Err(error_{f});\n+    return Ok(value_{f});\n     }}\n }}\n",
            10 + f
        ));
    }
    for i in 0..300 {
        raw.push_str(&format!(" unchanged context line {i}\n"));
    }
    let text = compress(dir.path(), raw.as_bytes(), 4096);
    for f in 0..12 {
        assert!(
            text.contains(&format!("diff --git a/src/m{f}.rs b/src/m{f}.rs")),
            "header {f} missing in:\n{text}"
        );
        assert!(
            text.contains(&format!("+    return Ok(value_{f});")),
            "{text}"
        );
    }
    // Context stays beside its change instead of folding into a distant copy.
    assert!(!text.contains("repeat=12 last="), "{text}");
    assert!(
        text.contains("-    return Err(error_0);\n +    return Ok(value_0);\n      }\n"),
        "{text}"
    );
    assert_eq!(original(dir.path(), &text), raw.as_bytes());
}

/// Git's default three lines of context put a hunk header four lines above
/// its first change: the header still locates the changes shown. A tier is
/// filled from both ends, so where the budget runs out one hunk may be cut
/// between its header and its change.
#[test]
fn hunk_headers_stay_with_their_changes_at_the_default_context() {
    let dir = tempfile::tempdir().unwrap();
    let mut raw = String::new();
    for f in 0..40 {
        raw.push_str(&format!(
            "diff --git a/src/m{f}.py b/src/m{f}.py\nindex 1111111..2222222 100644\n--- a/src/m{f}.py\n+++ b/src/m{f}.py\n@@ -{0},7 +{0},8 @@ def handler_{f}():\n     x = load()\n     y = parse(x)\n     z = check(y)\n-    return old_{f}(z)\n+    value = new_{f}(z)\n+    return value\n     # end\n     pass\n     done()\n",
            10 * f + 5
        ));
    }
    let text = compress(dir.path(), raw.as_bytes(), 4096);
    let shown: Vec<usize> = (0..40)
        .filter(|f| text.contains(&format!("+    value = new_{f}(z)\n")))
        .collect();
    assert!(
        shown.len() >= 5,
        "{} changes shown in:\n{text}",
        shown.len()
    );
    let headless: Vec<_> = shown
        .iter()
        .filter(|f| !text.contains(&format!("@@ def handler_{f}():\n")))
        .collect();
    assert!(
        headless.len() <= 1,
        "{headless:?} without header in:\n{text}"
    );
    assert_eq!(original(dir.path(), &text), raw.as_bytes());
}

/// Commit messages fold only with identical text, like changes: messages
/// that differ by a number are distinct evidence, not a template.
#[test]
fn commit_messages_differing_by_numbers_stay_distinct() {
    let dir = tempfile::tempdir().unwrap();
    let mut raw = String::new();
    for c in 0..40 {
        raw.push_str(&format!(
            "commit {c:040x}\nAuthor: A <a@example.com>\nDate:   Mon Jan 1 10:00:00 2024 +0000\n\n    Fix parser case {c}\n\ndiff --git a/src/m{c}.rs b/src/m{c}.rs\nindex 1111111..2222222 100644\n--- a/src/m{c}.rs\n+++ b/src/m{c}.rs\n@@ -1,2 +1,2 @@\n-old {c}\n+new {c}\n"
        ));
    }
    let text = compress(dir.path(), raw.as_bytes(), 4096);
    let messages = text.matches("    Fix parser case ").count();
    assert!(messages >= 5, "{messages} messages in:\n{text}");
    assert!(
        !text
            .lines()
            .any(|l| l.contains("similar=") && l.contains("Fix parser case")),
        "{text}"
    );
    assert_eq!(original(dir.path(), &text), raw.as_bytes());
}

/// A lockfile or minified file's diff becomes one counted line: its changes
/// lose their protection and the budget goes to the real files.
#[test]
fn lockfile_and_generated_diffs_become_one_counted_line() {
    let dir = tempfile::tempdir().unwrap();
    let words: Vec<String> = (0..400).map(letters).collect();
    let lock: Vec<String> = (0..150)
        .flat_map(|i| {
            [
                format!("-version = \"0.{i}.0\" # {}", words[i]),
                format!("+version = \"0.{i}.1\" # {}", words[i + 200]),
            ]
        })
        .collect();
    let raw = [
        diff_file(
            "src/auth.rs",
            &[
                "     fn is_expired(&self, now: u64) -> bool {".into(),
                "-        self.expires_at > now".into(),
                "+        self.expires_at >= now".into(),
                "     }".into(),
            ],
        ),
        diff_file("Cargo.lock", &lock),
        diff_file(
            "web/dist/app.min.js",
            &["-var a=1;".repeat(40), "+var a=2;".repeat(40)],
        ),
        diff_file(
            "src/billing.rs",
            &[
                "     let gross = self.total();".into(),
                "-        gross".into(),
                "+        gross - self.discount".into(),
            ],
        ),
    ]
    .concat();
    let text = anchored(dir.path(), &raw, Some(Profile::Git), &[]);
    assert!(
        text.contains("\n10-314 file=Cargo.lock changed=+150/-150 omitted\n"),
        "{text}"
    );
    assert!(
        text.contains("\n315-321 file=web/dist/app.min.js changed=+1/-1 omitted\n"),
        "{text}"
    );
    assert!(!text.contains("version = \"0."), "{text}");
    assert!(!text.contains("var a="), "{text}");
    assert!(text.contains("+        self.expires_at >= now"), "{text}");
    assert!(text.contains("+        gross - self.discount"), "{text}");
    assert!(text.starts_with("[scopelet v5 "), "{text}");
    assert!(
        text.contains(" omitted="),
        "the hidden lines are counted: {text}"
    );
    assert_eq!(original(dir.path(), &text), raw.as_bytes());
}

/// `git log -p`: a lockfile that several commits changed kept the line of the
/// first one, with its counts, and nothing said that the others touched it.
#[test]
fn a_lockfile_changed_by_several_commits_is_counted_for_all_of_them() {
    let dir = tempfile::tempdir().unwrap();
    let mut raw = String::new();
    for c in 1..=12 {
        let lock: Vec<String> = (0..20 + c)
            .map(|i| format!("+{} {c}", letters(i)))
            .collect();
        raw += &format!(
            "commit {c:040x}\nAuthor: A <a@example.com>\n\n    Bump {}\n\n",
            letters(c)
        );
        raw += &diff_file("Cargo.lock", &lock);
    }
    let at = |n: usize| {
        raw.lines()
            .enumerate()
            .filter(|(_, l)| l.starts_with("diff"))
            .nth(n)
            .unwrap()
            .0
            + 1
    };
    let added: usize = (1..=12).map(|c| 20 + c).sum();
    for profile in [None, Some(Profile::Git)] {
        let text = anchored(dir.path(), &raw, profile, &[]);
        let line = format!(
            "\n{} repeat=12 last={} file=Cargo.lock changed=+{added}/-0 omitted\n",
            at(0),
            at(11)
        );
        assert!(text.contains(&line), "{line:?} missing in:\n{text}");
        assert_eq!(original(dir.path(), &text), raw.as_bytes());
    }
}

/// A line of a command's output that a diff above it holds as well, as
/// context or in a lockfile: the repetition was looked up in a group the
/// diff's line never had, a panic that left the output as it was.
#[test]
fn output_that_repeats_a_line_of_a_diff_above_it_is_still_compressed() {
    let shard = |i: usize| format!(" shard {i} exit status {}", usize::from(i == 7));
    let output: String = (0..600)
        .map(|i| shard(if i == 300 { 7 } else { i % 4 }) + "\n")
        .collect();
    for file in ["ci/expected.txt", "Cargo.lock"] {
        let dir = tempfile::tempdir().unwrap();
        let context = [shard(3), shard(7), shard(9), "+x".into()];
        let diff = diff_file(file, &context);
        let first = diff.lines().count() + 2;
        let raw = format!("{diff}done\n{output}");
        let text = anchored(dir.path(), &raw, None, &[]);
        let folded = format!(
            "\n{first} similar=599 last={} {}\n{} {}\n",
            first + 599,
            shard(0),
            first + 300,
            shard(7)
        );
        assert!(text.contains(&folded), "{file}: {folded}\n{text}");
        assert_eq!(original(dir.path(), &text), raw.as_bytes());
    }
}

/// `git diff | head; cargo test`: the hunk announces more lines than it has,
/// and the indented output behind it was hidden as a lockfile's context.
#[test]
fn a_cut_lockfile_hunk_ends_where_the_next_output_begins() {
    let dir = tempfile::tempdir().unwrap();
    let lock: String = (0..300)
        .map(|i| {
            let name = letters(i);
            format!("-name = \"{name}-old\"\n+name = \"{name}-new\"\n version = \"1.{i}.0\"\n")
        })
        .collect();
    let diff = format!(
        "diff --git a/Cargo.lock b/Cargo.lock\nindex 1111111..2222222 100644\n--- a/Cargo.lock\n+++ b/Cargo.lock\n@@ -1,900 +1,900 @@\n{lock}"
    );
    let failure = "thread 'main' panicked at src/a.rs:2:5: ledger out of balance";
    for (said, output) in [
        (
            failure,
            format!("   Finished test profile\n  running 3 tests\n  {failure}\n  error: test failed, to rerun pass --lib\n"),
        ),
        (failure, format!("  {failure}\n")),
        (
            "ledger_test.go:57: balance = 1041",
            "--- FAIL: TestLedger (0.00s)\n    ledger_test.go:57: balance = 1041, want 1042\nFAIL\n".into(),
        ),
        (
            "  4 checks done, 1 to review",
            "  started\n  read 12 files\n  4 checks done, 1 to review\n  wrote report.html\n  bye\n".into(),
        ),
    ] {
        for profile in [None, Some(Profile::Git)] {
            let text = anchored(dir.path(), &format!("{diff}{output}"), profile, &[]);
            assert!(text.contains(said), "{said:?} missing in:\n{text}");
            assert!(
                text.contains(" file=Cargo.lock changed=+300/-300 omitted\n"),
                "{text}"
            );
        }
    }
    // The diff alone, cut: nothing of it comes out of its summary.
    let text = anchored(dir.path(), &diff, Some(Profile::Git), &[]);
    assert!(text.lines().count() <= 3, "{text}");
}

/// A lockfile's section ends where its diff does. The output of the command
/// run after `git diff` was labelled as the lockfile's and never shown, a
/// failing test included, however that output is indented.
#[test]
fn output_after_a_lockfile_diff_is_not_part_of_it() {
    let diff = "diff --git a/src/a.rs b/src/a.rs\nindex 1111111..2222222 100644\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1 +1 @@\n-old\n+new\ndiff --git a/Cargo.lock b/Cargo.lock\nindex 1111111..2222222 100644\n--- a/Cargo.lock\n+++ b/Cargo.lock\n@@ -1,3 +1,3 @@\n name\n-version = 1\n+version = 2\n end\n";
    for (gap, failure) in [
        ("", "error: test auth_expires failed at src/auth.rs:42:5"),
        ("\n", "   \u{d7} auth > error: expires at src/auth.ts:42:5"),
        ("", "- error: expires at src/auth.ts:42:5"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let raw = format!(
            "{diff}{gap}{}{failure}\n{}",
            distinct_lines(500),
            distinct_lines(500)
        );
        // Straight after the hunk too: indentation is no diff context.
        let indented = format!("{diff}{gap}{failure}\n{}", distinct_lines(1000));
        for raw in [raw, indented] {
            for profile in [None, Some(Profile::Git), Some(Profile::Tests)] {
                let text = anchored(dir.path(), &raw, profile, &[]);
                assert!(text.contains(failure), "{profile:?} {gap:?}:\n{text}");
                let end = 16 + gap.len();
                assert!(
                    text.contains(&format!("8-{end} file=Cargo.lock changed=+1/-1 omitted\n")),
                    "{text}"
                );
                assert_eq!(original(dir.path(), &text), raw.as_bytes());
            }
        }
    }
}

/// When the real files do not all fit, the densest changes come first: a
/// file of nothing but changes between two files whose changes sit among
/// context is no longer the one left out.
#[test]
fn lockfile_free_diffs_spend_the_budget_on_dense_files_first() {
    let dir = tempfile::tempdir().unwrap();
    let words: Vec<String> = (0..5000).map(letters).collect();
    let sparse = |offset: usize| -> Vec<String> {
        (0..60)
            .flat_map(|i| {
                [
                    format!("     let {} = {i};", words[offset + 3 * i]),
                    format!("     keep_{}();", words[offset + 3 * i + 1]),
                    format!("     note_{}();", words[offset + 3 * i + 2]),
                    format!("+    sparse_{}();", words[offset + i]),
                ]
            })
            .collect()
    };
    let dense: Vec<String> = (0..100)
        .flat_map(|i| {
            [
                format!("-    call_{}();", words[3000 + i]),
                format!("+    call_{}();", words[4000 + i]),
            ]
        })
        .collect();
    let raw = [
        diff_file("src/a.rs", &sparse(0)),
        diff_file("src/dense.rs", &dense),
        diff_file("src/c.rs", &sparse(1000)),
    ]
    .concat();
    let text = anchored(dir.path(), &raw, Some(Profile::Git), &[]);
    let dense_shown = (0..100)
        .filter(|i| text.contains(&format!("+    call_{}();", words[4000 + i])))
        .count();
    assert_eq!(dense_shown, 100, "{text}");
    assert!(text.contains("diff --git a/src/a.rs"), "{text}");
    assert_eq!(original(dir.path(), &text), raw.as_bytes());
}

// Listings.

/// A directory of more than eight entries in a `find` listing is summarized
/// by count and extension, with its first and last entries; a small one is
/// listed whole. A listing that fits is never folded.
#[test]
fn matches_without_line_numbers_are_not_read_as_a_listing() {
    let dir = tempfile::tempdir().unwrap();
    // `rg '^import'` into a pipe: `path:text`, no line number.
    let raw: String = (0..300)
        .map(|i| {
            let name = letters(i);
            format!("src/{}/{name}.ts:import {{ {name} }} from \"x\"\n", i % 3)
        })
        .collect();
    let output = anchored(dir.path(), &raw, Some(Profile::Search), &[]);
    // A summary of files would say the matches are names in a directory.
    assert!(!output.contains(" files="), "{output}");
    for match_line in raw.lines().take(20) {
        assert!(output.contains(match_line), "{match_line}\n{output}");
    }
}

#[test]
fn a_time_or_a_date_is_not_the_path_of_a_match() {
    let dir = tempfile::tempdir().unwrap();
    // `grep ready app.log`: the matches of one file, no path before them.
    for stamp in [
        "2026-12-01 07:",
        "2026-12-01T07:",
        "Dec  1 07:",
        "07:",
        "[07:",
    ] {
        let raw: String = (0..400)
            .map(|i| format!("{stamp}{:02}:{:02} {} ready\n", i / 60, i % 60, letters(i)))
            .collect();
        let output = anchored(dir.path(), &raw, Some(Profile::Search), &[]);
        assert!(!output.contains(" file="), "{output}");
        assert!(output.contains(raw.lines().nth(2).unwrap()), "{output}");
    }
    // Beside real matches, a path with digits and its context still group.
    let raw: String = (1..400)
        .map(|i| {
            let sep = if i % 3 == 0 { ':' } else { '-' };
            format!("logs/2026-12-01.log{sep}{i}{sep}07:00:01 {}\n", letters(i))
        })
        .collect();
    let output = anchored(dir.path(), &raw, Some(Profile::Search), &[]);
    assert!(
        output.contains(" file=logs/2026-12-01.log more="),
        "{output}"
    );
    assert!(!output.contains(" file=logs/2026 "), "{output}");
}

#[test]
fn listing_folds_large_directories_and_keeps_small_ones() {
    let dir = tempfile::tempdir().unwrap();
    let mut raw = String::from(".\n./README.md\n./src\n./src/lib\n");
    for i in 0..3 {
        raw.push_str(&format!("./src/lib/{}.rs\n", letters(i)));
    }
    raw.push_str("./src/components\n");
    for i in 0..400 {
        raw.push_str(&format!("./src/components/Widget{}.tsx\n", letters(i)));
    }
    raw.push_str("./src/components/index.ts\n./src/components/types.ts\n");
    let text = anchored(dir.path(), &raw, Some(Profile::Search), &[]);
    assert!(text.len() < raw.len() / 3, "{text}");
    assert!(
        text.contains("./src/components/ files=402 ext=tsx:400,ts:2\n"),
        "{text}"
    );
    assert!(text.contains("./src/components/Widgeta.tsx\n"), "{text}");
    assert!(text.contains("./src/components/types.ts\n"), "{text}");
    assert!(!text.contains("Widgetbc.tsx"), "{text}");
    for i in 0..3 {
        assert!(
            text.contains(&format!("./src/lib/{}.rs\n", letters(i))),
            "{text}"
        );
    }
    assert!(text.contains("./README.md\n"), "{text}");
    assert!(!text.contains("input:"), "{text}");
    let omitted: usize = first_line(&text)
        .split("omitted=")
        .nth(1)
        .and_then(|rest| rest.split(';').next())
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(omitted, 400);
    assert_eq!(original(dir.path(), &text), raw.as_bytes());

    // A listing that fits the budget is not folded: no name is hidden, even
    // under a build or dependency directory.
    let mut fits: String = raw.lines().take(150).map(|l| format!("{l}\n")).collect();
    for i in 0..20 {
        fits.push_str(&format!("./node_modules/pkg-{}/index.js\n", letters(i)));
    }
    let text = anchored(dir.path(), &fits, Some(Profile::Search), &[]);
    assert!(!text.contains(" files="), "{text}");
    assert!(text.contains("./node_modules/pkg-bj/index.js"), "{text}");
}

/// `ls -R` and `tree` listings fold the same way.
#[test]
fn listing_folds_ls_recursive_and_tree_output() {
    let dir = tempfile::tempdir().unwrap();
    let mut ls = String::from(".:\nREADME.md\nsrc\n\n./src:\n");
    for i in 0..800 {
        ls.push_str(&format!("module_{}.py\n", letters(i)));
    }
    ls.push_str("\n./src/static:\napp.css\n");
    let text = anchored(dir.path(), &ls, Some(Profile::Search), &[]);
    assert!(text.contains("./src/ files=800 ext=py:800\n"), "{text}");
    assert!(text.contains("./src/static:"), "{text}");
    assert!(text.contains("app.css"), "{text}");
    assert_eq!(original(dir.path(), &text), ls.as_bytes());

    let mut tree = String::from(".\n├── Cargo.toml\n└── src\n    ├── main.rs\n    └── handlers\n");
    for i in 0..500 {
        tree.push_str(&format!("        ├── handler_{}.rs\n", letters(i)));
    }
    tree.push_str("        └── mod.rs\n\n3 directories, 504 files\n");
    let text = anchored(dir.path(), &tree, Some(Profile::Search), &[]);
    assert!(
        text.contains("src/handlers/ files=501 ext=rs:501\n"),
        "{text}"
    );
    assert!(text.contains("└── mod.rs"), "{text}");
    assert!(text.contains("3 directories, 504 files"), "{text}");
    assert_eq!(original(dir.path(), &text), tree.as_bytes());
}

// Installs.

/// An install view keeps its warnings, errors and closing summary, never
/// the progress lines between them.
#[test]
fn install_views_keep_only_what_decides_the_outcome() {
    let dir = tempfile::tempdir().unwrap();
    let mut raw = String::from("npm install\n");
    for i in 0..300 {
        raw.push_str(&format!(
            "fetch http 200 https://registry.npmjs.org/pkg-{}\n",
            letters(i)
        ));
    }
    raw.push_str("npm WARN deprecated inflight@1.0.6: This module is not supported\n");
    for i in 300..600 {
        raw.push_str(&format!(
            "reify: timing reifyNode:node_modules/pkg-{}\n",
            letters(i)
        ));
    }
    raw.push_str("added 612 packages, and audited 613 packages in 9s\n");
    let output = compress::automatic_decision(
        raw.as_bytes(),
        Some(dir.path().into()),
        Some(Profile::Install),
        None,
    )
    .map(|(view, _)| view)
    .unwrap();
    let text = String::from_utf8(output.into_owned()).unwrap();
    assert!(text.len() <= 2048, "{}", text.len());
    assert!(
        text.contains("npm WARN deprecated inflight@1.0.6"),
        "{text}"
    );
    assert!(text.contains("added 612 packages"), "{text}");
    assert!(
        !text.contains("fetch http 200 https://registry.npmjs.org/pkg-ca\n"),
        "{text}"
    );
    assert_eq!(original(dir.path(), &text), raw.as_bytes());
}

/// Found on a real `pip install`: the line saying what was installed is the
/// outcome even when warnings follow it.
#[test]
fn install_views_keep_the_installed_summary() {
    let dir = tempfile::tempdir().unwrap();
    let mut raw = String::new();
    for i in 0..200 {
        raw.push_str(&format!(
            "Collecting pkg-{0}\n  Downloading pkg_{0}-1.0-py3-none-any.whl (64 kB)\n",
            letters(i)
        ));
    }
    raw.push_str("Installing collected packages: pkg-a, pkg-b\n");
    raw.push_str("Successfully installed pkg-a-1.0 pkg-b-1.0\n");
    raw.push_str(
        "WARNING: You are using pip version 21.2.4; however, version 26.0.1 is available.\n",
    );
    raw.push_str(
        "You should consider upgrading via the 'python3 -m pip install --upgrade pip' command.\n",
    );
    let output = compress::automatic_decision(
        raw.as_bytes(),
        Some(dir.path().into()),
        Some(Profile::Install),
        None,
    )
    .map(|(view, _)| view)
    .unwrap();
    let text = String::from_utf8(output.into_owned()).unwrap();
    assert!(
        text.contains("Successfully installed pkg-a-1.0 pkg-b-1.0"),
        "{text}"
    );
    assert!(
        text.contains("WARNING: You are using pip version"),
        "{text}"
    );
    assert!(!text.contains("Downloading pkg_ca"), "{text}");
}

// Tables.

/// One CSV cell read back as JSON: a quoted cell is a JSON string, a bare
/// one a JSON scalar when it parses as one, else a string.
fn cell(text: &str) -> Value {
    if text.starts_with('"') {
        return serde_json::from_str(text).unwrap();
    }
    serde_json::from_str::<Value>(text)
        .ok()
        .filter(|v| !v.is_string())
        .unwrap_or_else(|| Value::String(text.to_owned()))
}

/// The cells of a CSV line, split on commas outside JSON strings.
fn split(line: &str) -> Vec<&str> {
    let (mut parts, mut start, mut quoted, mut escaped) = (Vec::new(), 0, false, false);
    for (i, c) in line.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            ',' if !quoted => {
                parts.push(&line[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&line[start..]);
    parts
}

fn cells(line: &str) -> Vec<Value> {
    split(line).into_iter().map(cell).collect()
}

/// A table as a view writes it: `LABEL COLUMNS rows=N`, `rows=N/TOTAL` and
/// maybe `indices=RANGES` when only some rows are shown, then `constant` and
/// `omitted_columns` lines, then one CSV row per record.
struct Table {
    columns: Vec<String>,
    constant: serde_json::Map<String, Value>,
    omitted: Vec<String>,
    rows: Vec<Vec<Value>>,
    total: Option<usize>,
    indices: Option<Vec<usize>>,
}

impl Table {
    fn read(text: &str, label: &str) -> Self {
        let mut lines = text
            .lines()
            .skip_while(|l| !l.starts_with(&format!("{label} ")));
        let head = lines
            .next()
            .unwrap_or_else(|| panic!("no {label:?} table in {text}"));
        let (columns, counts) = head[label.len() + 1..]
            .rsplit_once(" rows=")
            .unwrap_or_else(|| panic!("not a CSV table: {head}"));
        let (counts, indices) = match counts.split_once(" indices=") {
            Some((counts, ranges)) => (
                counts,
                Some(
                    ranges
                        .split(',')
                        .flat_map(|part| match part.split_once('-') {
                            Some((a, b)) => (a.parse().unwrap()..=b.parse().unwrap()).collect(),
                            None => vec![part.parse().unwrap()],
                        })
                        .collect(),
                ),
            ),
            None => (counts, None),
        };
        let (shown, total) = match counts.split_once('/') {
            Some((shown, total)) => (shown, Some(total.parse().unwrap())),
            None => (counts, None),
        };
        let mut table = Self {
            columns: cells(columns)
                .into_iter()
                .map(|v| v.as_str().unwrap().to_owned())
                .collect(),
            constant: serde_json::Map::new(),
            omitted: Vec::new(),
            rows: Vec::new(),
            total,
            indices,
        };
        for line in lines {
            if let Some(pairs) = line.strip_prefix("constant ") {
                for pair in split(pairs) {
                    let (key, value) = pair.split_once('=').unwrap();
                    table
                        .constant
                        .insert(cell(key).as_str().unwrap().to_owned(), cell(value));
                }
            } else if let Some(names) = line.strip_prefix("omitted_columns ") {
                table.omitted = cells(names)
                    .into_iter()
                    .map(|v| v.as_str().unwrap().to_owned())
                    .collect();
            } else {
                let row = cells(line);
                assert_eq!(row.len(), table.columns.len(), "{line}");
                table.rows.push(row);
            }
        }
        assert_eq!(table.rows.len(), shown.parse::<usize>().unwrap(), "{text}");
        table
    }
    /// Every row as the object it was: its columns, then its constants.
    fn objects(&self) -> Vec<Value> {
        self.rows
            .iter()
            .map(|row| {
                let mut object: serde_json::Map<String, Value> = self
                    .columns
                    .iter()
                    .cloned()
                    .zip(row.iter().cloned())
                    .collect();
                object.extend(self.constant.clone());
                Value::Object(object)
            })
            .collect()
    }
}

/// The JSON after a `NAME ` prefix on a view line.
fn json_after(text: &str, prefix: &str) -> Value {
    let line = text
        .lines()
        .find_map(|l| l.strip_prefix(prefix))
        .unwrap_or_else(|| panic!("no {prefix:?} line in {text}"));
    serde_json::from_str(line).unwrap()
}

/// A complete table has no positional footer: the header says the display
/// is complete, and constant columns are named once.
#[test]
fn a_complete_table_carries_only_the_header() {
    let dir = tempfile::tempdir().unwrap();
    let records: Vec<Value> = (0..60)
        .map(|i| json!({"identifier": i, "status": "ok", "region": "eu-west"}))
        .collect();
    let raw = records
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    let text = compress(dir.path(), raw.as_bytes(), 4096);
    assert!(first_line(&text).ends_with(" complete]\n"), "{text}");
    assert_eq!(text.matches("[scopelet ").count(), 1, "{text}");
    assert_eq!(
        text.lines().nth(1),
        Some("table identifier rows=60"),
        "{text}"
    );
    let table = Table::read(&text, "table");
    assert_eq!(table.objects(), records);
    assert_eq!(original(dir.path(), &text), raw.as_bytes());
}

/// A top-level array keeps its table and names its constant columns once.
#[test]
fn tables_name_constant_columns_once() {
    let dir = tempfile::tempdir().unwrap();
    let rows: Vec<Value> = (0..80)
        .map(|i| json!({"id": i, "region": "eu-west-3", "status": "ok", "owner": "platform-team"}))
        .collect();
    let raw = rows
        .iter()
        .map(|r| r.to_string())
        .collect::<Vec<_>>()
        .join("\n");
    let text = compress(dir.path(), raw.as_bytes(), 4096);
    let table = Table::read(&text, "table");
    assert_eq!(table.columns, ["id"]);
    assert_eq!(table.objects(), rows);
    assert!(table.indices.is_none(), "{text}");
    assert_eq!(text.matches("eu-west-3").count(), 1, "{text}");
}

/// Tables of scalars are a header and CSV rows; every shown cell reads back
/// as the very value it holds, digits, types and edge spaces included.
#[test]
fn tables_read_back_cell_for_cell() {
    let dir = tempfile::tempdir().unwrap();
    let tricky = [
        "12",
        "1e5",
        "true",
        "null",
        "",
        " edge",
        "a,b",
        "say \"hi\"",
        "k=v",
        "[x]",
        "tab\tin",
        "plain words",
        "é unicode",
    ];
    let rows: Vec<Value> = (0..400)
        .map(|i| {
            json!({
                "id": i,
                "text": tricky[i % tricky.len()],
                "ratio": if i % 2 == 0 { json!(0.10) } else { json!(-3) },
                "flag": i % 3 == 0,
                "exact": 900719925474099312345u128,
                "region": "eu-west",
            })
        })
        .collect();
    let raw = rows
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    let text = compress(dir.path(), raw.as_bytes(), 4096);
    assert!(first_line(&text).contains(" omitted="), "{text}");
    assert_eq!(
        text.lines().nth(2),
        Some("constant exact=900719925474099312345,region=eu-west")
    );
    let table = Table::read(&text, "table");
    assert_eq!(table.total, Some(400));
    let indices = table.indices.clone().unwrap();
    assert_eq!(indices.len(), table.rows.len());
    for (object, &i) in table.objects().iter().zip(&indices) {
        assert_eq!(object, &rows[i], "row {i}");
    }
    assert_eq!(original(dir.path(), &text), raw.as_bytes());
}

/// A table with a nested cell stays a JSON table: CSV would split it.
#[test]
fn nested_cells_keep_the_json_table() {
    let dir = tempfile::tempdir().unwrap();
    let raw = (0..300)
        .map(|i| json!({"id": i, "tags": ["a", "b"], "note": format!("n{i}")}).to_string())
        .collect::<Vec<_>>()
        .join("\n");
    let text = compress(dir.path(), raw.as_bytes(), 4096);
    assert!(
        text.lines().nth(1).unwrap().starts_with("table {"),
        "{text}"
    );
}

/// An object whose array of same-keyed objects dominates it is shown as its
/// other fields, then that array as a table whose constant columns appear
/// once; every value survives exactly, nulls and long decimals included.
#[test]
fn json_envelope_with_a_dominant_array_becomes_a_table() {
    let dir = tempfile::tempdir().unwrap();
    let items: Vec<Value> = (0..30)
        .map(|i| {
            json!({
                "apiVersion": "v1",
                "kind": "Pod",
                "name": format!("api-{}", letters(i)),
                "phase": if i == 17 { "CrashLoopBackOff" } else { "Running" },
                "restarts": i % 4,
                "quota": null,
            })
        })
        .collect();
    let exact: Value = serde_json::from_str("900719925474099312345.10").unwrap();
    let document = json!({
        "apiVersion": "v1",
        "kind": "List",
        "items": items,
        "metadata": {"resourceVersion": exact},
    });
    let raw = serde_json::to_string_pretty(&document).unwrap();
    let text = compress(dir.path(), raw.as_bytes(), 4096);
    assert!(first_line(&text).ends_with(" complete]\n"), "{text}");
    let envelope = json_after(&text, "envelope ");
    assert_eq!(
        envelope,
        json!({"apiVersion": "v1", "kind": "List", "metadata": {"resourceVersion": exact}})
    );
    assert!(text.contains("900719925474099312345.10"), "{text}");
    let table = Table::read(&text, "table=/items");
    assert_eq!(
        Value::Object(table.constant.clone()),
        json!({"apiVersion": "v1", "kind": "Pod", "quota": null})
    );
    assert_eq!(table.objects(), items);
    assert!(text.contains("CrashLoopBackOff"), "{text}");
    assert_eq!(original(dir.path(), &text), raw.as_bytes());
}

/// No field is invented: items with different keys are not a table, and an
/// array too large to show whole keeps the line view.
#[test]
fn json_items_that_differ_or_overflow_keep_the_line_view() {
    let dir = tempfile::tempdir().unwrap();
    let mut items: Vec<Value> = (0..30)
        .map(|i| json!({"name": format!("job-{}", letters(i)), "state": "done"}))
        .collect();
    items[9] = json!({"name": "job-j", "state": "failed", "error": "OOMKilled"});
    let raw = serde_json::to_string_pretty(&json!({"items": items, "count": 30})).unwrap();
    let text = compress(dir.path(), raw.as_bytes(), 4096);
    assert!(!text.contains("table="), "{text}");
    assert!(text.contains("OOMKilled"), "{text}");

    let big: Vec<Value> = (0..400)
        .map(|i| json!({"name": format!("job-{}", letters(i)), "detail": letters(i * 7919)}))
        .collect();
    let raw = serde_json::to_string_pretty(&json!({"items": big})).unwrap();
    let text = compress(dir.path(), raw.as_bytes(), 4096);
    assert!(!text.contains("table="), "{text}");
    assert_eq!(original(dir.path(), &text), raw.as_bytes());
}

/// Found on real `gh api` responses (165 to 265 KB on one line): their
/// objects' short fields become a table, nested and long fields are named,
/// and the rows that do not fit are counted.
#[test]
fn json_minified_api_responses_show_a_projected_table() {
    let dir = tempfile::tempdir().unwrap();
    let mut pulls: Vec<Value> = (0..40)
        .map(|i| {
            json!({
                "number": 3500 + i,
                "state": if i == 7 { "closed" } else { "open" },
                "title": format!("printer: fix case {}", letters(i)),
                "locked": false,
                "body": "long description ".repeat(90),
                "user": {"login": format!("dev-{}", letters(i)), "id": i},
                "labels": [{"name": "bug"}],
            })
        })
        .collect();
    pulls[36]["title"] = json!("error: release build failed");
    let raw = serde_json::to_string(&pulls).unwrap();
    let text = compress(dir.path(), raw.as_bytes(), 4096);
    let table = Table::read(&text, "table");
    // The row carrying a diagnostic comes first, wherever it is.
    assert!(text.contains("error: release build failed"), "{text}");
    assert_eq!(table.columns, ["number", "state", "title"]);
    assert_eq!(
        Value::Object(table.constant.clone()),
        json!({"locked": false})
    );
    assert_eq!(table.omitted, ["body", "labels", "user"]);
    assert_eq!(table.total, Some(40));
    let rows = &table.rows;
    assert_eq!(
        rows[0],
        [json!(3500), json!("open"), json!("printer: fix case a")]
    );
    assert_eq!(rows[7][1], "closed");
    let header = first_line(&text);
    assert!(
        header.contains(&format!(
            " omitted={} abridged={};",
            40 - rows.len(),
            rows.len()
        )) || (rows.len() == 40 && header.contains(" omitted=0 abridged=40;")),
        "{header}"
    );
    assert_eq!(original(dir.path(), &text), raw.as_bytes());

    // The envelope of a search response keeps its scalars.
    let search = json!({"total_count": 251, "incomplete_results": false, "items": pulls});
    let raw = search.to_string();
    let text = compress(dir.path(), raw.as_bytes(), 4096);
    assert_eq!(
        json_after(&text, "envelope "),
        json!({"total_count": 251, "incomplete_results": false})
    );
    assert!(
        !Table::read(&text, "table=/items").rows.is_empty(),
        "{text}"
    );
}

/// Found on real `gh api` responses: one link column is kept and the other
/// links are named, so the rows that matter fit.
#[test]
fn json_projections_keep_one_link_column() {
    let dir = tempfile::tempdir().unwrap();
    let issues: Vec<Value> = (0..30)
        .map(|i| {
            let base = format!("https://api.github.com/repos/acme/app/issues/{i}");
            json!({
                "number": i,
                "title": format!("issue {}", letters(i)),
                "url": base,
                "html_url": format!("https://github.com/acme/app/issues/{i}"),
                "comments_url": format!("{base}/comments"),
                "events_url": format!("{base}/events"),
                "user": {"login": "dev", "bio": "x".repeat(1500)},
            })
        })
        .collect();
    let raw = serde_json::to_string(&issues).unwrap();
    let text = compress(dir.path(), raw.as_bytes(), 4096);
    let table = Table::read(&text, "table");
    assert_eq!(table.columns, ["html_url", "number", "title"]);
    assert_eq!(table.omitted, ["comments_url", "events_url", "url", "user"]);
    assert_eq!(table.rows.len(), 30, "{text}");
}

/// A field that only some objects carry, and an envelope's
/// nested field, are named rather than silently left out, and the header is
/// not complete.
#[test]
fn json_projections_name_every_field_they_leave_out() {
    let dir = tempfile::tempdir().unwrap();
    let mut rows: Vec<Value> = (0..40)
        .map(|i| json!({"id": i, "name": format!("n{}", letters(i)), "blob": "z".repeat(1200)}))
        .collect();
    rows[0] = json!({"id": 0, "name": "alpha", "blob": "z".repeat(1200)});
    rows[1]["secret_payload"] = json!("X".repeat(1500));
    let raw = serde_json::to_string(&rows).unwrap();
    let text = compress(dir.path(), raw.as_bytes(), 4096);
    let table = Table::read(&text, "table");
    assert!(
        table.omitted.contains(&"secret_payload".to_owned()),
        "{text}"
    );
    assert!(table.omitted.contains(&"blob".to_owned()), "{text}");
    assert!(!first_line(&text).ends_with(" complete]\n"), "{text}");

    let search = json!({"total_count": 40, "meta": {"page": 1}, "items": rows});
    let raw = search.to_string();
    let text = compress(dir.path(), raw.as_bytes(), 4096);
    let envelope = text.lines().find(|l| l.starts_with("envelope ")).unwrap();
    assert!(
        envelope.ends_with(r#" omitted_fields=["meta"]"#),
        "{envelope}"
    );
    assert!(envelope.contains(r#""total_count":40"#), "{envelope}");
}

/// Pieces of real outputs glued at random, repeated with changing numbers:
/// whatever a command prints, every profile gives a view or the output, and no
/// failure. `SCOPELET_FUZZ` sets the number of outputs.
#[test]
fn no_output_and_no_command_line_makes_scopelet_fail() {
    let pieces = [
        "#",
        "##",
        "1",
        "007",
        "12.5s",
        "%",
        "0x1f",
        "deadbeef1",
        "-1-",
        "::",
        "/",
        ".",
        " ",
        "  ",
        "\t",
        "\r",
        "\r\r",
        "\u{1b}[31m",
        "\u{1b}[0m",
        "\u{1b}]0;t\u{7}",
        "\u{1b}",
        "\u{1}",
        "\u{0}",
        "é",
        "␍",
        "日本",
        "\u{301}",
        "\u{2028}",
        "\u{a0}",
        "🎉",
        "error: ",
        "error/",
        "Error::new",
        "warning: ",
        "E  ",
        "No such file or directory",
        "Permission denied",
        "not ok ",
        "CRITICAL",
        "cannot",
        "FATAL",
        "diff --git a/x b/x",
        "diff --git a/Cargo.lock b/Cargo.lock",
        "--- a/x",
        "+++ b/x",
        "@@ -1,2 +1,2 @@",
        "@@ -1 +1,9999999999999999999 @@",
        "commit 1a2b3c4d5e6f",
        "+",
        "-",
        "FAILED a.py::t[é.b]",
        "FAILED a.py::",
        "_____ t _____",
        "_____ A.t[x.y] _____",
        "a.py:3: ",
        "FAIL a.test.js",
        "PASS ",
        "● ",
        "● Console",
        " FAIL  a.ts > b > é",
        "at f (a.js:1:2)",
        "--- FAIL: T/a (0.00s)",
        "=== RUN   T/a",
        "=== NAME  T",
        "=== PAUSE T",
        "    x_test.go:3: no",
        "panic: ",
        "ok  \tp\t0.1s",
        "---- t stdout ----",
        "thread 't' panicked at src/a.rs:1:2:",
        "test result: ok. 1 passed; 0 failed; 0 ignored;",
        "test result: FAILED. 99999999999999999999 passed; 1 failed; 0 ignored;",
        "src/a.rs:12:",
        "src/é.rs-13-",
        "2026-12-01T10:00:00Z ",
        "12:00:00",
        "0f9e8d7c-0017-4b3a-9c8d-7e6f5a4b3c2d",
        "{",
        "}",
        "[",
        "]",
        "\"",
        ",",
        ":",
        "{\"a\":1,\"a\":2}",
        "{\"a\":\"é\"}",
        "drwxr-xr-x  2 a b 64 Dec  1 10:00 ",
        "├── ",
        "│   ",
        "└── ",
        "total 4",
        "./a/b/c.rs",
        "[scopelet ",
        "| ",
        "'",
        "\\",
        "$(",
        "&&",
        ";",
        "python -m",
        "uv run",
        "pnpm exec",
        "yarn",
        "git -C",
        "cargo test",
        "rg -n",
        "sed -n",
        "npx",
        "cat",
        "cd",
        "--",
        "-",
        "=",
        "2>&1",
        "\u{feff}",
    ];
    let mut state = 88172645463325252u64;
    let mut random = |n: usize| -> usize {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state % n as u64) as usize
    };
    let dir = tempfile::tempdir().unwrap();
    let profiles = [
        None,
        Some(Profile::Tests),
        Some(Profile::Search),
        Some(Profile::Git),
        Some(Profile::Logs),
        Some(Profile::FileRead),
        Some(Profile::Install),
    ];
    let cases = std::env::var("SCOPELET_FUZZ").map_or(300, |n| n.parse().unwrap());
    let mut views = 0;
    for case in 0..cases {
        let mut raw = String::new();
        for _ in 0..1 + random(12) {
            if raw.len() > 40_000 {
                break;
            }
            let line: Vec<&str> = (0..1 + random(6))
                .map(|_| pieces[random(pieces.len())])
                .collect();
            let line = line.join(["", " "][random(2)]) + ["", " 1 of 1"][random(2)];
            let _ = scopelet::commands::classify(&line);
            let _ = scopelet::commands::classify_lenient(&line);
            let _ = scopelet::commands::program(&line);
            let _ = scopelet::commands::invokes_wrapper(&line);
            let _ = scopelet::commands::anchors(&line);
            let long = "é ab".repeat([0, 0, 0, 0, 0, 0, 0, 700][random(8)]);
            let kind = random(3);
            for i in 0..[1, 1, 3, 12, 60, 200][random(6)] {
                // A counter, a state, a rare value, and now and then none.
                let number = [i, i % 2, usize::from(i % 23 == 7)][kind];
                let number = if random(30) == 0 {
                    "#".into()
                } else {
                    number.to_string()
                };
                raw += &line.replacen('1', &number, 1 + random(3));
                raw += &long;
                raw += ["\n", "\n", "\n", "\r\n", "\r", ""][random(6)];
            }
        }
        let profile = profiles[random(profiles.len())];
        let budget = [None, Some(1024), Some(4096)][random(3)];
        let name = format!("case {case}: {profile:?} {budget:?}");
        let run = std::panic::catch_unwind(|| {
            scopelet::compress::failure_signature(&raw);
            let cache = Some(dir.path().to_path_buf());
            compress::automatic_decision(raw.as_bytes(), cache, profile, budget)
                .map(|(view, decision)| (view.into_owned(), decision.reason))
        });
        let kept = || {
            let path = std::env::temp_dir().join("scopelet-failing-output.txt");
            std::fs::write(&path, &raw).unwrap();
            path
        };
        let Ok(Ok((view, reason))) = run else {
            panic!("{name}: {run:?}, output in {}", kept().display());
        };
        if reason == compress::Reason::Compressed {
            views += 1;
            let view = String::from_utf8(view).unwrap();
            assert!(original(dir.path(), &view) == raw.as_bytes(), "{name}");
        } else {
            assert!(view == raw.as_bytes(), "{name}");
        }
        // As a read of files, cut anywhere.
        let cut = random(raw.len() + 1);
        let files = [("a".to_owned(), cut), ("b".to_owned(), raw.len() - cut)];
        let read = compress::automatic_read(
            "cli",
            None,
            raw.as_bytes(),
            Some(dir.path().to_path_buf()),
            Some(Profile::FileRead),
            budget,
            &["é".to_owned(), "error".to_owned()],
            &files,
        );
        assert!(!read.is_empty(), "{name}");
    }
    assert!(views * 10 > cases, "{views} views of {cases}");
}

/// What a listing could not read and the total it ends with are in view, as
/// for a search: without them the listing looks whole.
#[test]
fn a_cut_listing_keeps_its_errors_and_its_last_line() {
    let dir = tempfile::tempdir().unwrap();
    let mut find: String = (0..20)
        .map(|i| format!("./big/{}.rs\n", letters(i)))
        .collect();
    for i in 0..500 {
        let name = letters(i);
        find.push_str(&format!("./some/long/{name}/deeper/a.rs\n"));
        if i == 400 {
            find.push_str("find: ./some/locked: Permission denied\n");
        }
    }
    find.push_str("./last/of/all.rs\n");
    let text = anchored(dir.path(), &find, Some(Profile::Search), &[]);
    assert!(text.contains(" files=20 "), "{text}");
    assert!(
        text.contains("422 find: ./some/locked: Permission denied\n"),
        "{text}"
    );
    assert!(text.ends_with("./last/of/all.rs\n"), "{text}");
    assert!(text.len() <= Profile::Search.budget(), "{}", text.len());

    // Errors by the hundred leave most of the view to the listing.
    let mut locked = find.clone();
    for i in 0..400 {
        locked.push_str(&format!("find: ./no/{}: Permission denied\n", letters(i)));
    }
    let text = anchored(dir.path(), &locked, Some(Profile::Search), &[]);
    assert!(text.len() <= Profile::Search.budget(), "{}", text.len());
    assert!(text.contains(" files=20 "), "{text}");
    let errors = text.matches("Permission denied").count();
    assert!((10..100).contains(&errors), "{errors}\n{text}");
    let last = format!("find: ./no/{}: Permission denied\n", letters(399));
    assert!(text.ends_with(&last), "{text}");

    let mut tree = String::from(".\n");
    for i in 0..400 {
        let name = letters(i);
        tree.push_str(&format!("├── d{name}\n│   ├── {name}.rs\n│   └── o.rs\n"));
    }
    tree.push_str("├── big\n");
    for i in 0..20 {
        tree.push_str(&format!("│   ├── {}.rs\n", letters(i)));
    }
    tree.push_str("\n401 directories, 820 files\n");
    let text = anchored(dir.path(), &tree, Some(Profile::Search), &[]);
    assert!(text.contains(" 401 directories, 820 files\n"), "{text}");
    assert_eq!(original(dir.path(), &text), tree.as_bytes());

    // `ls -R` prints an error between the names of a directory.
    let mut ls = String::from(".:\nsrc\n\n./src:\n");
    for i in 0..800 {
        ls.push_str(&format!("module_{}.py\n", letters(i)));
        if i == 300 {
            ls.push_str("ls: ./src/locked: Permission denied\n");
        }
    }
    let text = anchored(dir.path(), &ls, Some(Profile::Search), &[]);
    assert!(text.contains(" files=800 ext=py:800\n"), "{text}");
    assert!(
        text.contains("ls: ./src/locked: Permission denied"),
        "{text}"
    );
}

/// `-12-` in a file name reads as a context line of `grep -n`: one such path
/// and no directory of the listing was summarized any more.
#[test]
fn a_dated_file_name_does_not_hide_that_a_text_is_a_listing() {
    let dir = tempfile::tempdir().unwrap();
    let mut raw: String = (0..900)
        .map(|i| format!("./src/components/{}.tsx\n", letters(i)))
        .collect();
    raw.push_str("./_posts/2026-12-01-title.md\n");
    let text = anchored(dir.path(), &raw, Some(Profile::Search), &[]);
    assert!(
        text.contains("./src/components/ files=900 ext=tsx:900\n"),
        "{text}"
    );
}

/// A match cut for its length, or standing for identical ones, is in view.
#[test]
fn a_file_whose_matches_are_all_shown_counts_none_as_missing() {
    let dir = tempfile::tempdir().unwrap();
    let raw: String = (0..60)
        .map(|i| {
            let text = if i == 30 {
                format!("needle {}", "word ".repeat(1800))
            } else {
                format!("needle {} {}", letters(i * 31), letters(i * 57 + 9))
            };
            format!("a.rs:{}:{text}\n", i * 7 + 1)
        })
        .collect();
    let text = anchored(dir.path(), &raw, Some(Profile::Search), &[]);
    assert!(text.contains("text_truncated"), "{text}");
    assert!(first_line(&text).contains("omitted=0 "), "{text}");
    assert!(text.contains(" file=a.rs\n"), "{text}");
    assert!(!text.contains("more="), "{text}");
}

/// Colours are the runner's, not part of what it reports.
#[test]
fn coloured_test_output_is_summarized_like_plain_output() {
    let dir = tempfile::tempdir().unwrap();
    let noise: String = (0..300)
        .map(|i| {
            format!(
                "worker {} took job {}\n",
                letters(i * 31),
                letters(i * 57 + 9)
            )
        })
        .collect();
    let pytest = |red: &str, off: &str| {
        let tests = ["bad", "worse"];
        let blocks: String = tests
            .iter()
            .map(|t| {
                format!(
                    "{red}______ {t} ______{off}\n\n    def {t}():\n{red}>       assert 1 == 2{off}\n{red}E       assert 1 == 2{off}\n\n{red}tests/a.py{off}:3: AssertionError\n"
                )
            })
            .collect();
        let summary: String = tests
            .iter()
            .map(|t| format!("{red}FAILED{off} tests/a.py::{t} - assert 1 == 2\n"))
            .collect();
        format!(
            "===== test session starts =====\n{noise}======= FAILURES =======\n{blocks}=== short test summary info ===\n{summary}{red}===== {red}2 failed{off}, 120 passed{red} in 0.10s{off}{red} ====={off}\n"
        )
    };
    let cargo = |green: &str, off: &str| -> String {
        (0..3)
            .map(|_| format!("running 90 tests\n{noise}\ntest result: {green}ok{off}. 90 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s\n\n"))
            .collect()
    };
    for (plain, coloured, expected) in [
        (
            pytest("", ""),
            pytest("\x1b[31m", "\x1b[0m"),
            "failed=2: tests/a.py::bad (tests/a.py:3), tests/a.py::worse (tests/a.py:3)",
        ),
        (
            cargo("", ""),
            cargo("\x1b[32m", "\x1b[0m"),
            "totals runs=3 passed=270 failed=0 ignored=0",
        ),
    ] {
        for raw in [plain, coloured] {
            let text = anchored(dir.path(), &raw, Some(Profile::Tests), &[]);
            assert!(text.contains(expected), "{expected}\n{text}");
        }
    }
}

/// A title sequence without its end stops at the next sequence, as terminals
/// do: the text after it was printed, and is shown.
#[test]
fn an_unfinished_title_sequence_does_not_hide_the_text_after_it() {
    let dir = tempfile::tempdir().unwrap();
    let mut raw: String = (0..400)
        .map(|i| format!("{} {}\n", letters(i * 31), letters(i * 57 + 9)))
        .collect();
    raw.push_str("\x1b]0;title\x1b[31merror: disk full\x1b[0m\n");
    raw.push_str("\x1b]0;one\x1b\\two \x1b]0;three\x07four\ndone\n");
    let text = anchored(dir.path(), &raw, None, &[]);
    assert!(text.contains(" error: disk full\n"), "{text}");
    assert!(text.contains(" two four\n"), "{text}");
    assert!(!text.contains("title"), "{text}");
}

/// Each name of a failure list searched its block again: 0.1 MB took seconds.
#[test]
fn a_failure_list_that_repeats_a_name_is_read_once() {
    let n = 20_000;
    let raw = format!(
        "running 1 test\nfailures:\n\n---- a stdout ----\n{}failures:\n{}\ntest result: FAILED. 0 passed; {n} failed; 0 ignored; 0 measured\n",
        "x\n".repeat(n),
        "    a\n".repeat(n)
    );
    let started = std::time::Instant::now();
    compress::failure_signature(&raw);
    let elapsed = started.elapsed();
    assert!(elapsed.as_secs() < 5, "{elapsed:?}");
}

/// An error the listing shows in its place takes nothing from the room of
/// those it does not reach.
#[test]
fn errors_a_listing_shows_leave_room_for_the_ones_behind_the_cut() {
    let dir = tempfile::tempdir().unwrap();
    let error = |name: &str| format!("find: ./{name}{}: Permission denied\n", "x".repeat(60));
    let mut raw = error("early") + &error("second");
    for d in 0..60 {
        raw.extend((0..30).map(|i| format!("./{}/{}.rs\n", letters(d), letters(d * 40 + i))));
    }
    raw.push_str(&error("late"));
    raw.push_str("./last.rs\n");
    let text = search(dir.path(), &raw);
    assert!(text.contains(" files="), "{text}");
    for name in ["early", "second", "late"] {
        assert_eq!(text.matches(&error(name)).count(), 1, "{name}: {text}");
    }
    assert!(text.ends_with(" ./last.rs\n"), "{text}");
}

/// Files whose names differ by a number share a template: each still counts
/// its own matches.
#[test]
fn similar_matches_of_several_files_are_counted_in_their_own() {
    let dir = tempfile::tempdir().unwrap();
    let raw: String = (1..=2)
        .map(|f| {
            let calls = (3..103).map(|i| format!("m{f}.rs:{i}:needle\n"));
            let own = letters(f);
            format!("m{f}.rs:1:alpha{own}\nm{f}.rs:2:beta{own}\n") + &calls.collect::<String>()
        })
        .collect();
    let text = search(dir.path(), &raw);
    assert!(text.contains(" similar=200 "), "{text}");
    assert!(first_line(&text).contains("omitted=0 "), "{text}");
    assert!(text.contains(" file=m2.rs\n"), "{text}");
    assert!(!text.contains("more="), "{text}");

    // Each file has 61 matches; one of `v2.ts` is shown by a line of `v1.ts`.
    let raw: String = (1..=2)
        .map(|f| {
            let calls = (2..62).map(|i| format!("v{f}.ts:{i}:router.get{f}x{i}q()\n"));
            format!("v{f}.ts:1:import router\n") + &calls.collect::<String>()
        })
        .collect();
    let text = search(dir.path(), &raw);
    assert!(text.contains("1 similar=2 last=62 v1.ts:1:"), "{text}");
    for file in ["v1.ts", "v2.ts"] {
        let more = text.split_once(&format!("file={file} more=")).unwrap().1;
        let more: usize = more.lines().next().unwrap().parse().unwrap();
        // Shown under their file, or with it on a line of their own.
        let own = &file[..2];
        let router = format!("router.get{}x", &own[1..]);
        assert_eq!(more + text.matches(&router).count() + 1, 61, "{text}");
    }
}

/// A colour on one line does not change how the others are read.
#[test]
fn a_stray_colour_does_not_hide_which_test_failed() {
    let dir = tempfile::tempdir().unwrap();
    let noise: String = (0..400)
        .map(|i| format!("worker {} took {}\n", letters(i * 31), letters(i * 57)))
        .collect();
    let end = "=== short test summary info ===\nFAILED t.py::test_bad - assert 1\rx\n=== 1 failed, 3 passed in 0.10s ===\n";
    for start in ["", "\x1b[0m"] {
        let raw = format!("{start}{noise}{end}");
        let text = anchored(dir.path(), &raw, Some(Profile::Tests), &[]);
        assert!(text.contains("failed=1: t.py::test_bad"), "{text}");
    }
}

/// Saving and restoring the cursor prints nothing: its digits are not part of
/// the exit code next to them.
#[test]
fn cursor_sequences_leave_no_digit_behind() {
    let dir = tempfile::tempdir().unwrap();
    let raw = format!(
        "\x1b7\x1b[31mERROR: exit code 1\x1b[0m\x1b8\n\x1b=ready\x1b>\n{}",
        "building\n".repeat(500)
    );
    let text = compress(dir.path(), raw.as_bytes(), 2048);
    assert!(text.contains(" ERROR: exit code 1\n"), "{text}");
    assert!(text.contains(" ready\n"), "{text}");
    assert_eq!(original(dir.path(), &text), raw.as_bytes());
}

/// A package's verdict ends its tests' reports: the panic of the next one is
/// not where they failed.
#[test]
fn a_go_failure_is_not_located_in_another_package() {
    let dir = tempfile::tempdir().unwrap();
    let passed = "ok  \texample.org/x\t0.01s\n".repeat(200);
    let view = |own: &str| {
        let raw = format!(
            "{passed}--- FAIL: TestQuiet (0.00s)\n{own}FAIL\nFAIL\texample.org/a\t0.02s\npanic: startup\n\ngoroutine 1 [running]:\nexample.org/b.init.0()\n\t/work/b/setup.go:37 +0x2a\nFAIL\texample.org/b\t0.03s\nFAIL\n"
        );
        anchored(dir.path(), &raw, Some(Profile::Tests), &[])
    };
    let text = view("");
    assert!(text.contains("failed=1: TestQuiet\n"), "{text}");
    let text = view("    a_test.go:9: no\n");
    assert!(
        text.contains("failed=1: TestQuiet (a_test.go:9)\n"),
        "{text}"
    );
}

/// pytest counts a test that fails and whose teardown does too twice.
#[test]
fn a_failure_and_a_teardown_error_of_one_test_are_two() {
    let dir = tempfile::tempdir().unwrap();
    let summary = "=== short test summary info ===\nFAILED t.py::test_db - assert 1\nERROR t.py::test_db - teardown\n=== 1 failed, 1 error in 1.0s ===\n";
    let raw = format!("{}{summary}", "collecting ...\n".repeat(300));
    let text = anchored(dir.path(), &raw, Some(Profile::Tests), &[]);
    assert!(text.contains("failed=2: t.py::test_db"), "{text}");
    // The same summary again is the same two.
    let text = anchored(
        dir.path(),
        &format!("{raw}{summary}"),
        Some(Profile::Tests),
        &[],
    );
    assert!(text.contains("failed=2: t.py::test_db"), "{text}");
}

/// Ten lines are a group whose rare values are shown, two of them included.
#[test]
fn two_rare_values_among_ten_lines_are_shown() {
    let dir = tempfile::tempdir().unwrap();
    for count in [10, 11, 12] {
        let raw: String = (0..count)
            .map(|i| {
                let status = [404, 503].get(count - 1 - i).unwrap_or(&200);
                format!("GET /items/{i} {status}\n")
            })
            .chain(std::iter::once("heartbeat\n".repeat(1000)))
            .collect();
        let text = compress(dir.path(), raw.as_bytes(), 2048);
        for status in [" 404\n", " 503\n"] {
            assert!(text.contains(status), "{count}: {text}");
        }
    }
}

/// The location of an error is not one of the locations of the warnings in the
/// same file.
#[test]
fn the_location_of_an_error_stays_apart_from_those_of_warnings() {
    let dir = tempfile::tempdir().unwrap();
    let raw: String = (1..=300)
        .map(|i| {
            let line = match i {
                155 => "error[E0308]: mismatched types",
                _ => "warning: unused variable",
            };
            format!("{line}\n --> src/lib.rs:{i}:9\n")
        })
        .collect();
    let text = anchored(dir.path(), &raw, Some(Profile::Tests), &[]);
    assert!(text.contains(" error[E0308]: mismatched types\n"), "{text}");
    assert!(text.contains(" --> src/lib.rs:155:9\n"), "{text}");
}

/// Records that are all the same are one line of constants and their number,
/// however many they are: nothing is left out.
#[test]
fn identical_records_are_counted_on_one_line() {
    let dir = tempfile::tempdir().unwrap();
    let row = r#"{"level":"info","msg":"all good","status":200}"#;
    let raw = format!("{row}\n").repeat(2000);
    let text = compress(dir.path(), raw.as_bytes(), 1024);
    assert!(first_line(&text).ends_with(" complete]\n"), "{text}");
    let body = text.split_once('\n').unwrap().1;
    assert_eq!(
        body,
        "table rows=2000\nconstant level=info,msg=all good,status=200\n"
    );
    let raw = format!(
        "{{\"kind\":\"List\",\"items\":[{}{row}]}}",
        format!("{row},").repeat(999)
    );
    let text = compress(dir.path(), raw.as_bytes(), 1024);
    assert!(
        text.contains("\ntable=/items rows=1000\nconstant "),
        "{text}"
    );
}

/// A query's text that fits its budget is shown whole: the one status that
/// differs is not one of three similar lines.
#[test]
fn a_query_result_that_fits_folds_identical_lines_only() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(Some(dir.path().into())).unwrap();
    let data = |texts: &[&str]| {
        let mut data = Dataset::default();
        for (i, text) in texts.iter().enumerate() {
            scopelet::sources::ingest(
                &mut data,
                &store,
                &format!("log{i}"),
                text.as_bytes().to_vec(),
                None,
                scopelet::model::Format::Text,
            )
            .unwrap();
        }
        data
    };
    let few = "GET /health 200\nGET /health 500\nGET /health 200\n";
    let text = compress::compact(&data(&[few]), &store, 4096).unwrap();
    assert!(text.contains("GET /health 500"), "{text}");
    assert!(first_line(&text).ends_with(" complete]\n"), "{text}");
    // Texts that fit one by one and not together still fold.
    let many: String = (0..60).map(|i| format!("step {i} done\n")).collect();
    let text = compress::compact(&data(&[&many, &many, &many]), &store, 1024).unwrap();
    assert!(text.contains(" similar=60 "), "{text}");
}

/// A lockfile's diff cut in the middle of its hunk hides no line of what the
/// next command printed, though it is indented as context is.
#[test]
fn a_cut_lockfile_diff_does_not_hide_the_next_error() {
    let dir = tempfile::tempdir().unwrap();
    for (old, new) in [(0, 300), (50, 300)] {
        let packages: String = (0..100)
            .map(|i| format!("+name = \"{}\"\n+version = \"1.0.0\"\n", letters(i)))
            .collect();
        let raw = format!(
            "diff --git a/uv.lock b/uv.lock\nindex 1..2 100644\n--- a/uv.lock\n+++ b/uv.lock\n@@ -111,{old} +112,{new} @@\n{packages}  \u{d7} No solution found when resolving dependencies:\n  \u{2570}\u{2500}\u{25b6} Because httpx is pinned twice\n"
        );
        let text = anchored(dir.path(), &raw, Some(Profile::Git), &[]);
        assert!(
            text.contains("file=uv.lock changed=+200/-0 omitted"),
            "{text}"
        );
        assert!(text.contains("No solution found"), "{text}");
        assert!(text.contains("httpx is pinned twice"), "{text}");
    }
}

/// `--word-diff` marks changes inside its lines: they are not counted as none.
#[test]
fn a_word_diff_of_a_lockfile_is_not_summarized_as_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let body: String = (0..150)
        .map(|i| {
            format!(
                "{}:\n  version [-\"1.0.0\"-]{{+\"1.0.1\"+}}\n\n",
                letters(i)
            )
        })
        .collect();
    let raw = format!(
        "diff --git a/yarn.lock b/yarn.lock\nindex 1..2 100644\n--- a/yarn.lock\n+++ b/yarn.lock\n@@ -1,450 +1,450 @@\n{body}"
    );
    let text = anchored(dir.path(), &raw, Some(Profile::Git), &[]);
    assert!(!text.contains("changed=+0/-0"), "{text}");
    assert!(text.contains("{+\"1.0.1\"+}"), "{text}");
}

/// A search for `error` finds diagnostics only: the first matches of each file
/// still go before the others of the largest.
#[test]
fn matches_that_are_diagnostics_leave_room_for_every_file() {
    let dir = tempfile::tempdir().unwrap();
    let mut raw = String::new();
    for (file, count) in [("api", 250), ("auth", 2), ("web", 250)] {
        for i in 1..=count {
            raw.push_str(&format!(
                "logs/{file}.log:{i}: ERROR request {} refused\n",
                letters(i)
            ));
        }
    }
    let text = anchored(dir.path(), &raw, Some(Profile::Search), &[]);
    let auth = text
        .find("logs/auth.log")
        .unwrap_or_else(|| panic!("{text}"));
    assert!(text[auth..].contains(&format!("2: ERROR request {} refused", letters(2))));
    assert!(text.contains("file=logs/api.log more="), "{text}");
    assert!(text.contains("logs/web.log"), "{text}");
}

/// A table too long to show whole keeps both ends of what it ranks alike, and
/// a warning goes before what is no diagnostic.
#[test]
fn a_partial_table_shows_its_end_and_its_warnings() {
    let dir = tempfile::tempdir().unwrap();
    let rows = |odd: usize, level: [&str; 2], message: [&str; 2]| -> String {
        (0..1000)
            .map(|i| {
                let at = usize::from(i == odd);
                json!({"level":level[at],"msg":message[at],"seq":i}).to_string() + "\n"
            })
            .collect()
    };
    let raw = rows(998, ["ERROR", "ERROR"], ["connection refused", "disk full"]);
    let text = compress(dir.path(), raw.as_bytes(), 4096);
    assert!(text.contains("\ndisk full,998\n"), "{text}");
    let raw = rows(500, ["INFO", "WARN"], ["health check", "replica lag"]);
    let text = compress(dir.path(), raw.as_bytes(), 4096);
    assert!(text.contains("\nWARN,replica lag,500\n"), "{text}");
}

/// A few lines have a state when most of them share one value, however many
/// others there are; a counter over as few is none.
#[test]
fn four_statuses_among_a_few_lines_are_all_shown() {
    let dir = tempfile::tempdir().unwrap();
    let noise = "heartbeat\n".repeat(1000);
    let raw: String = (0..12)
        .map(|i| {
            let status = [304, 404, 503].get(11 - i).unwrap_or(&200);
            format!("GET /items/{i} {status}\n")
        })
        .chain([noise.clone()])
        .collect();
    let text = compress(dir.path(), raw.as_bytes(), 2048);
    for status in [" 304\n", " 404\n", " 503\n"] {
        assert!(text.contains(status), "{text}");
    }
    let raw: String = (0..14)
        .map(|i| format!("worker took slot {}\n", i % 7))
        .chain([noise])
        .collect();
    let text = compress(dir.path(), raw.as_bytes(), 2048);
    assert!(text.contains(" similar=14 last=14 "), "{text}");
}

/// Where a failure happened is shown under it, though a warning named the same
/// place before.
#[test]
fn the_location_of_an_error_is_shown_even_when_a_warning_named_it() {
    let dir = tempfile::tempdir().unwrap();
    let mut raw = String::new();
    for i in 1..=150 {
        raw.push_str(&format!(
            "Warning: deprecated option\n    at loadConfig (config.ts:{i}:9)\n"
        ));
    }
    raw.push_str("TypeError: Cannot read properties of undefined\n    at loadConfig (config.ts:75:9)\n    at main (app.ts:10:2)\n");
    let text = anchored(dir.path(), &raw, Some(Profile::Tests), &[]);
    let error = text
        .find("TypeError: Cannot")
        .unwrap_or_else(|| panic!("{text}"));
    assert!(text[error..].contains("(config.ts:75:9)"), "{text}");
}

/// A test and its teardown that both failed are located each by its own
/// section.
#[test]
fn a_teardown_error_is_located_by_its_own_section() {
    let dir = tempfile::tempdir().unwrap();
    for (test, title) in [
        ("test_db.py::test_x", "test_x"),
        ("test_db.py::TestDb::test_x", "TestDb.test_x"),
    ] {
        for phase in ["teardown", "setup"] {
            let raw = format!(
                "{}==== ERRORS ====\n____ ERROR at {phase} of {title} ____\n\nconftest.py:27: RuntimeError\n==== FAILURES ====\n____ {title} ____\n\ntest_db.py:10: AssertionError\n==== short test summary info ====\nFAILED {test} - assert 1 == 2\nERROR {test} - RuntimeError\n==== 1 failed, 200 passed, 1 error in 1.00s ====\n",
                "test_a.py::test_ok PASSED\n".repeat(200)
            );
            let text = anchored(dir.path(), &raw, Some(Profile::Tests), &[]);
            assert!(
                text.contains(&format!(
                    "\nfailed=2: {test} (test_db.py:10), {test} (conftest.py:27)\n"
                )),
                "{text}"
            );
        }
    }
}

/// jest erases its progress before it writes a header over it.
#[test]
fn a_redrawn_header_still_names_its_file() {
    let dir = tempfile::tempdir().unwrap();
    for redraw in [
        "\r\x1b[2K",
        "\x1b[2K\r",
        "\r",
        "RUNS src/cart.test.ts\r\x1b[2K",
    ] {
        let raw = format!(
            "{}FAIL src/tax.test.ts\n  \u{25cf} validates input\n      at assert (src/tax.test.ts:12:8)\n{redraw}\x1b[31mFAIL\x1b[39m src/cart.test.ts\n  \u{25cf} validates input\n      at assert (src/cart.test.ts:17:22)\n\nTests: 2 failed, 200 passed\n",
            "PASS src/ok.test.ts\n".repeat(200)
        );
        let text = anchored(dir.path(), &raw, Some(Profile::Tests), &[]);
        assert!(
            text.contains("\nfailed=2: validates input (src/tax.test.ts:12), validates input (src/cart.test.ts:17)\n"),
            "{redraw:?}: {text}"
        );
    }
}

/// A Go test that expects a program to panic passes: its verdict says so.
#[test]
fn a_panic_a_passing_go_test_printed_is_no_failure() {
    let dir = tempfile::tempdir().unwrap();
    let ok = "=== RUN   TestOk\n--- PASS: TestOk (0.00s)\n".repeat(150);
    let panic =
        "panic: simulated crash\n\ngoroutine 1 [running]:\nmain.main()\n\t/work/main.go:19 +0x2a\n";
    let raw = format!(
        "{ok}=== RUN   TestChild\n{panic}--- PASS: TestChild (0.01s)\nPASS\nok  \texample.org/cli\t0.031s\n"
    );
    let text = anchored(dir.path(), &raw, Some(Profile::Tests), &[]);
    assert!(!text.contains("failed="), "{text}");
    // Without a verdict of its own, or behind another's, it stands.
    let raw = format!(
        "{ok}=== RUN   TestChild\n{panic}FAIL\texample.org/cli\t0.031s\n=== RUN   TestChild\n--- PASS: TestChild (0.01s)\nPASS\nok  \texample.org/b\t0.031s\n"
    );
    let text = anchored(dir.path(), &raw, Some(Profile::Tests), &[]);
    assert!(
        text.contains("\nfailed=1: TestChild (/work/main.go:19)\n"),
        "{text}"
    );
}

/// A panic inside the standard library is located where the program called it.
#[test]
fn a_go_panic_is_located_outside_of_the_standard_library() {
    let dir = tempfile::tempdir().unwrap();
    let ok = "=== RUN   TestOk\n--- PASS: TestOk (0.00s)\n".repeat(150);
    for root in ["/usr/local/go", "/opt/homebrew/Cellar/go/1.26.0/libexec"] {
        let raw = format!(
            "{ok}=== RUN   TestParse\n--- FAIL: TestParse (0.00s)\npanic: regexp: Compile [recovered]\n\ngoroutine 31 [running]:\ntesting.tRunner.func1.2()\n\t{root}/src/testing/testing.go:2133 +0x1a0\npanic()\n\t{root}/src/runtime/panic.go:859 +0x120\nregexp.MustCompile()\n\t{root}/src/regexp/regexp.go:313 +0xb4\nexample.org/mod.TestParse()\n\t/work/src/mod/parser_test.go:40 +0x8\nFAIL\texample.org/mod\t0.02s\nFAIL\n"
        );
        let text = anchored(dir.path(), &raw, Some(Profile::Tests), &[]);
        assert!(
            text.contains("\nfailed=1: TestParse (/work/src/mod/parser_test.go:40)\n"),
            "{text}"
        );
    }
}

/// Where a capture left out its middle is shown in a flood of diagnostics, and
/// in a listing.
#[test]
fn the_place_of_a_capture_gap_is_always_shown() {
    let dir = tempfile::tempdir().unwrap();
    let errors: String = (0..3000)
        .map(|i| format!("error: {} went wrong in {}\n", letters(i), letters(i * 7)))
        .collect();
    let files: String = (0..3000)
        .map(|i| format!("src/{}/{}.rs\n", letters(i / 2), letters(i)))
        .collect();
    for (raw, profile) in [(errors, Profile::Tests), (files, Profile::Search)] {
        let at = raw[..raw.len() / 2].rfind('\n').unwrap() + 1;
        let gap = scopelet::process::Gap {
            at,
            bytes: 70,
            lines: 7,
        };
        let marked = String::from_utf8(gap.mark(raw.into_bytes())).unwrap();
        let text = anchored(dir.path(), &marked, Some(profile), &[]);
        assert!(first_line(&text).contains(" omitted="), "{text}");
        assert!(
            text.contains("[... 7 lines (70 bytes) left out here: "),
            "{text}"
        );
    }
}
