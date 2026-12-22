//! Output is cut anywhere: by a limit, a kill, a full disk. Whatever the
//! scanners written by hand are given, they answer; none reads past the end.
use scopelet::{commands, compress, model::*, recovery, session, shell, sources, store::Store};

/// Texts whose cuts fall inside what each scanner reads: escapes, terminal
/// sequences, quotes, hunks, reports, options that take a value.
const OUTPUTS: &[&str] = &[
    "{\"a\\\\\\\"b\": \"c\\u00e9\\\\\", \"a\": [1.5e+400, {\"é\": \"\\\"\"}, -0]}",
    "{\"id\":1,\"m\":\"x\\\"\"}\n{\"id\":2,\"m\":\"\\\\\"}\n",
    "\u{1b}[1;31mFAILED\u{1b}[0m a\u{1b}]8;;http://é\u{1b}\\b\u{1b}]0;t\u{7}\u{1b}(B é\rdone 12.5%\r\n",
    "id 123e4567-e89b-12d3-a456-426614174000 0x7f 2026-12-22T10:11:12.137Z 1.2KiB #3\n",
    "diff --git a/x b/x\nindex 1..2 100644\n--- a/x\n+++ b/x\n@@ -1,2 +1,2 @@ f\n-a\n+b\n c\n\\ No newline\n",
    "=== RUN   TestA/b\n--- FAIL: TestA (0.0s)\n    --- FAIL: TestA/b (0.0s)\n        a_test.go:7: want 1\nFAIL\nexit status 1\n",
    "running 1 test\ntest a::b ... FAILED\n\nfailures:\n\n---- a::b stdout ----\nthread 'a::b' (1) panicked at src/a.rs:3:5:\nboom\n\ntest result: FAILED. 0 passed; 1 failed\n",
    "src/a.rs:12:let x = 1;\nsrc/a.rs-13-é\n--\nsrc/b-2.rs:4:FAILED tests/t.py::t - assert 1 == 2\n",
];

const COMMANDS: &[&str] = &[
    "A='é b' cargo test -- \"x\\d y\" 2>&1 | tail -n 5 && ls > /dev/null || x\\ y",
    "uv run --extra dev --package a -- pytest -k 'a or b' 2> /dev/null",
    "gh run view 1 --job 2 --log | grep -A 3 -e 'fail.*\\[x\\]' --regexp=a --include b",
    "bash -lc \"cd a; npx --yes jest\" < in",
];

/// Every beginning of `text`, itself included.
fn cuts(text: &str) -> impl Iterator<Item = &str> {
    (0..=text.len())
        .filter(|&i| text.is_char_boundary(i))
        .map(|i| &text[..i])
}

#[test]
fn a_command_cut_anywhere_is_read_without_a_panic() {
    for command in COMMANDS {
        for cut in cuts(command) {
            if let Some(script) = shell::parse(cut) {
                script.plan();
            }
            commands::classify(cut);
            commands::classify_lenient(cut);
            commands::program(cut);
            commands::invokes_wrapper(cut);
            commands::anchors(cut);
            commands::pattern_anchors(cut);
            session::prompt_anchors(cut);
            let words: Vec<String> = cut.split(' ').map(str::to_owned).collect();
            commands::profile(&words);
            commands::argv_anchors(&words);
            commands::filter(&words);
        }
    }
}

#[test]
fn an_output_cut_anywhere_is_read_without_a_panic() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(Some(dir.path().join("cache"))).unwrap();
    for output in OUTPUTS {
        for cut in cuts(output) {
            compress::failure_signature(cut);
            compress::detect(cut);
            for format in [Format::Text, Format::Json, Format::Jsonl] {
                let mut data = Dataset::default();
                let raw = cut.as_bytes().to_vec();
                // An error is an answer: what is cut is often not valid.
                let read = sources::ingest(&mut data, &store, "f", raw, None, format);
                assert!(read.is_ok() || format != Format::Text, "{cut:?}");
                if read.is_ok() {
                    let _ = compress::compact(&data, &store, 1024);
                }
            }
            // Text as a view shows it, searched in the original.
            let id = store.put("blob", cut.as_bytes()).unwrap();
            recovery::search(&store, &id, &["é".into()], (false, false), 0, None).unwrap();
        }
    }
}
