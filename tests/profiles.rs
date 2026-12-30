//! Command profiles: which commands hooks recognize, and the compact view
//! budget and exact-size threshold each profile gives its output.
use scopelet::commands::{Profile, classify, classify_lenient, invokes_wrapper, profile, program};
use serde_json::{Value, json};

fn args(command: &str) -> Vec<String> {
    command.split_whitespace().map(str::to_owned).collect()
}

#[test]
fn safe_families_are_recognized_with_their_profile() {
    for (command, expected) in [
        ("python3 -m pytest -x", Profile::Tests),
        ("python -m unittest discover", Profile::Tests),
        ("python3 -m mypy src", Profile::Tests),
        ("uv run pytest", Profile::Tests),
        (
            "uv run --no-project --with pytest python -m pytest -v tests",
            Profile::Tests,
        ),
        ("uv run --python 3.12 mypy src", Profile::Tests),
        ("npx tsc --noEmit", Profile::Tests),
        ("npx vitest run", Profile::Tests),
        ("npx prettier --check .", Profile::Tests),
        ("npx playwright test", Profile::Tests),
        ("pnpm exec eslint .", Profile::Tests),
        ("bunx jest", Profile::Tests),
        ("npx -y tsc --noEmit", Profile::Tests),
        ("npx --yes jest", Profile::Tests),
        ("yarn jest", Profile::Tests),
        ("yarn tsc --noEmit", Profile::Tests),
        ("bun test", Profile::Tests),
        ("make test", Profile::Tests),
        ("make lint", Profile::Tests),
        ("cargo nextest run", Profile::Tests),
        ("cargo doc --no-deps", Profile::Tests),
        ("cargo fmt --check", Profile::Tests),
        ("go build ./...", Profile::Tests),
        ("go vet ./...", Profile::Tests),
        ("ruff check .", Profile::Tests),
        ("ruff format --check", Profile::Tests),
        ("mypy src", Profile::Tests),
        ("./gradlew test", Profile::Tests),
        ("mvn -q verify", Profile::Tests),
        ("dotnet build", Profile::Tests),
        ("npm test -w packages/api", Profile::Tests),
        ("pytest -x tests", Profile::Tests),
        // Watching turned off, and an `f` that is an option's value.
        ("npm test -- --watchAll=false", Profile::Tests),
        ("npx jest --watchAll=false", Profile::Tests),
        ("pytest -rf tests", Profile::Tests),
        ("pytest -rfE tests", Profile::Tests),
        ("pytest -kfoo tests", Profile::Tests),
        ("pytest --ff tests", Profile::Tests),
        // Letters that mean a watch or a loop for another tool only.
        ("npx jest -w 4", Profile::Tests),
        ("npx jest -t name", Profile::Tests),
        ("gradle build --info", Profile::Tests),
        ("python manage.py test", Profile::Tests),
        ("python3 scripts/check.py", Profile::Tests),
        ("dotnet test", Profile::Tests),
        ("./gradlew test --tests RunTest", Profile::Tests),
        ("mvn -DskipITs verify", Profile::Tests),
        ("go test -fuzz=FuzzParse -fuzztime=10s ./p", Profile::Tests),
        ("go test -run FuzzParse ./p", Profile::Tests),
        ("go test ./p -args -fuzz=x", Profile::Tests),
        ("ruff check -vo watch.txt", Profile::Tests),
        ("npx playwright test --trace on", Profile::Tests),
        ("npx playwright test --reporter=line", Profile::Tests),
        ("git log -p", Profile::Git),
        ("git -C repo log --stat", Profile::Git),
        ("git --no-pager blame src/lib.rs", Profile::Git),
        ("git grep -n token", Profile::Git),
        ("git log --follow src/lib.rs", Profile::Git),
        ("rg 'fn \\w+' src", Profile::Search),
        ("find . -name *.rs -type f", Profile::Search),
        ("ls -R src", Profile::Search),
        ("ls -laR", Profile::Search),
        ("tree src", Profile::Search),
        ("jq .items data.json", Profile::Logs),
        ("docker logs api", Profile::Logs),
        ("kubectl logs pod/api --tail 200", Profile::Logs),
        ("cat src/lib.rs", Profile::FileRead),
        ("nl src/lib.rs", Profile::FileRead),
        ("head -n 50 src/lib.rs", Profile::FileRead),
        ("tail -200 build.log", Profile::FileRead),
        ("sed -n 10,80p src/lib.rs", Profile::FileRead),
        ("cat scopelet.txt", Profile::FileRead),
        ("rg rtk src", Profile::Search),
        ("git ls-files", Profile::Search),
        ("npm install", Profile::Install),
        ("npm ci", Profile::Install),
        ("pnpm add -D vitest", Profile::Install),
        ("yarn add jest", Profile::Install),
        ("yarn install --frozen-lockfile", Profile::Install),
        ("bun install", Profile::Install),
        ("pip install -r requirements.txt", Profile::Install),
        ("python3 -m pip install requests", Profile::Install),
        ("uv sync", Profile::Install),
        ("uv pip install ruff", Profile::Install),
        ("brew install ripgrep", Profile::Install),
        ("brew upgrade", Profile::Install),
        ("bundle install", Profile::Install),
        ("gh run view 123 --log", Profile::Logs),
        ("gh run view --log-failed 123", Profile::Logs),
        ("gh run view -R o/r 123 --log", Profile::Logs),
        ("gh run view --job 456 --log", Profile::Logs),
        ("gh pr diff", Profile::Git),
        ("gh pr diff 12", Profile::Git),
    ] {
        assert_eq!(profile(&args(command)), Some(expected), "{command}");
    }
}

#[test]
fn writing_waiting_or_unknown_commands_are_not_recognized() {
    for command in [
        "find . -delete",
        "find . -exec rm {} ;",
        "find . -execdir ls ;",
        "find . -ok rm ;",
        "find . -fprint out",
        "sed -i s/a/b/ file",
        "sed -n 1p",
        "tail -f build.log",
        "tail --follow=name build.log",
        "head",
        "docker logs -f api",
        "kubectl logs --follow api",
        "git -p log",
        "git --paginate log",
        "git log --ext-diff",
        "cargo fmt",
        "npx some-tool",
        "npx -y some-tool",
        "npx -p typescript tsc",
        "yarn some-tool",
        "yarn jest --watch",
        "uv run ./script",
        "uv run --with rich python app.py",
        "python3 -m http.server",
        "make install",
        "pip uninstall requests",
        "brew uninstall ripgrep",
        "python3 -m pip list",
        "git ls-remote origin",
        "ls -la",
        "jq .",
        "tee out",
        "xargs rm",
        "awk 1 file",
        "scopelet run --auto -- npm test",
        "/usr/local/bin/rtk cargo test",
        "node /x/skills/scopelet/scripts/scopelet.mjs expand last",
        "npm test -- --watch",
        // Watch, loop and interactive modes under their other spellings.
        "npm test -- --watchAll",
        "npx jest --watchAll",
        "yarn jest --watchAll=true",
        "npx tsc -w",
        "npx tsc --noEmit -w",
        "npx playwright test --ui",
        "npx playwright test --debug",
        "gradle test --continuous",
        "./gradlew test -t",
        "pytest -f",
        "pytest --looponfail tests",
        "python -m pytest -f",
        "uv run pytest -f tests",
        "dotnet watch test",
        "node --test --watch-path=src",
        "npx playwright test --ui-port=8080",
        // Node keeps watching with `--watch=false`.
        "node --test --watch=false",
        "npx jest --watch=false",
        "npx playwright test --ui-host=0.0.0.0",
        "npx playwright test --ui=true",
        "pytest -xf tests",
        "pytest -fx tests",
        "uv run pytest -vf",
        "ruff check -w .",
        "ruff check -nw .",
        "uv run ruff check -w",
        "npx tsc -W",
        "npx tsc --w",
        "npx tsc --noEmit --Watch",
        // Fuzzing runs until it is stopped, or finds something.
        "go test -fuzz=FuzzParse",
        "go test -fuzz FuzzParse ./p",
        "go test -test.fuzz=FuzzParse",
        "go test -fuzz=FuzzParse ./p -args -fuzztime=2s",
        // A debugger is waited for.
        "./gradlew test --debug-jvm",
        "mvn test -Dmaven.surefire.debug",
        "pytest --trace",
        "python -m pytest --trace tests",
        // An application that is run, whatever its arguments are called.
        "dotnet run --project src/App test",
        "dotnet run -- check",
        "python manage.py runserver",
        "python3 manage.py shell",
        "python3 server.py --port 80",
        "python3 src/main.py --reload",
        "./gradlew bootRun check",
        "./gradlew :app:run --args=test test",
        "mvn spring-boot:run verify",
        // A picker without a run, a browser, a run that never ends.
        "gh run view --log",
        "gh run view -R o/r --log",
        "gh run view 123",
        "gh run view 123 --log --web",
        "gh run watch 123",
        "gh pr diff 12 -w",
        "gh pr diff 12 --web=true",
        "gh pr view 12",
        "gh api repos/o/r",
    ] {
        assert_eq!(profile(&args(command)), None, "{command}");
    }
}

#[test]
fn profile_budgets_grow_with_what_the_output_is_for() {
    assert_eq!(Profile::Tests.budget(), 4096);
    for profile in [Profile::Search, Profile::Git, Profile::Logs] {
        assert_eq!(profile.budget(), 8192);
        assert_eq!(profile.small(), 2048);
    }
    assert_eq!(Profile::FileRead.budget(), 16384);
    assert_eq!(Profile::FileRead.small(), 32768);
    assert_eq!(Profile::Install.budget(), 2048);
    assert_eq!(Profile::Install.small(), 2048);
}

#[test]
fn command_lines_are_classified_and_wrappers_found_by_words() {
    assert_eq!(classify("cd sub && cargo test 2>&1"), Some(Profile::Tests));
    assert_eq!(classify("RUST_LOG=1 rg x | head"), Some(Profile::Search));
    assert_eq!(classify("echo $HOME"), None);
    assert!(invokes_wrapper("scopelet expand last"));
    assert!(invokes_wrapper("cd x && rtk cargo test"));
    assert!(invokes_wrapper(
        "node skills/scopelet/scripts/scopelet.mjs doctor"
    ));
    assert!(invokes_wrapper("FOO=$X scopelet doctor"));
    assert!(!invokes_wrapper("cat ~/notes/scopelet-ideas.md"));
    assert!(!invokes_wrapper("rg rtk src"));
    // Outside the strict grammar (globs, `$`, `;`) a wrapper is still the
    // program a command runs, never a word among its arguments.
    assert!(!invokes_wrapper("rg rtk src/*.rs"));
    assert!(!invokes_wrapper("grep -rn scopelet *.md"));
    assert!(!invokes_wrapper("ls $HOME/.config/scopelet"));
    assert!(invokes_wrapper("$HOME/.config/scopelet/bin/scopelet stats"));
    assert!(invokes_wrapper("cd $DIR; rtk cargo test"));
    assert!(invokes_wrapper(
        "for f in *.log; do scopelet compress --file $f; done"
    ));
    assert!(invokes_wrapper("node $SKILL/scripts/scopelet.mjs doctor"));
}

/// The output of `scopelet expand` was compressed a second time, or replaced by
/// "already shown", when a comment or an escaped quote came before it.
#[test]
fn a_comment_or_an_escaped_quote_hides_no_command() {
    for command in [
        "# Let's see the original\nscopelet expand last",
        "cargo test | tail # it's long\nscopelet expand last",
        "echo \"say \\\"hi\\\" now\"; scopelet expand last",
        "echo \"a\\\"b\"; scopelet expand last",
        "echo \"a\\\\\"; scopelet expand last",
    ] {
        assert!(invokes_wrapper(command), "{command}");
    }
    for command in [
        "echo hi # \nls $X; # scopelet expand last",
        "echo $X a#b; echo '# scopelet'",
        "echo \"\\\"; scopelet expand last\" $X",
    ] {
        assert!(!invokes_wrapper(command), "{command}");
    }
    assert_eq!(
        classify_lenient("# Let's run the tests\ncargo test"),
        Some(Profile::Tests)
    );
}

#[test]
fn hosts_that_compress_afterwards_classify_composed_reads_leniently() {
    for command in [
        "sed -n 1,80p src/a.rs; sed -n 200,260p src/b.rs",
        "sed -n 1,80p src/a.rs\nsed -n 1,9p src/b.rs",
        "cat src/a.rs src/b.rs",
        "cat -n src/a.rs",
        "nl -ba src/a.rs | sed -n 40,120p",
        "nl -b a src/a.rs | head -50",
        "cd sub; cat \"my file.rs\" 2>/dev/null",
        "cat src/*.rs",
    ] {
        assert_eq!(
            classify_lenient(command),
            Some(Profile::FileRead),
            "{command}"
        );
    }
    // Loop and conditional bodies are read like any other command.
    for (command, expected) in [
        ("for f in a b; do cat \"$f\"; done", Profile::FileRead),
        (
            "for d in a b; do (cd $d && cargo test); done",
            Profile::Tests,
        ),
        ("if [ -d x ]; then rg foo x; fi", Profile::Search),
    ] {
        assert_eq!(classify_lenient(command), Some(expected), "{command}");
    }
    // Strictly parsed lines keep their profile; the lenient reading only
    // fills in what the strict grammar rejects.
    assert_eq!(
        classify_lenient("cargo test; echo done"),
        Some(Profile::Tests)
    );
    assert_eq!(
        classify_lenient("echo 'a;b' | rg x src"),
        Some(Profile::Search)
    );
    for command in [
        "cat",
        "cat -",
        "cat -A f",
        "nl -x f",
        "echo $HOME; ls",
        "cat > f <<EOF\nx\nEOF",
    ] {
        assert_eq!(classify_lenient(command), None, "{command}");
    }
    // Codex's execution grammar is unchanged.
    assert_eq!(classify("sed -n 1,9p a; sed -n 1,9p b"), None);
    assert_eq!(classify("cat a b"), None);
}

#[test]
fn the_journaled_program_is_a_bare_name() {
    for (command, expected) in [
        ("cd sub && cargo test 2>&1", Some("cargo")),
        ("FOO=1 /usr/bin/python3 x.py; echo ok", Some("python3")),
        ("echo start; nl -ba f | sed -n 1,9p", Some("nl")),
        ("cd sub", None),
        // Compound syntax: the reserved words are not programs.
        ("for f in a b; do cat \"$f\"; done", Some("cat")),
        ("for i in 1 2; do echo $i; done", Some("echo")),
        ("while read l; do grep x f; done < list", Some("grep")),
        ("if test -f x; then cargo test; fi", Some("cargo")),
        ("time cargo build", Some("cargo")),
        ("done", None),
        ("make deploy", Some("make")),
        ("./scripts/do\\ it.sh --token=abc", Some("other")),
        ("", None),
    ] {
        assert_eq!(program(command).as_deref(), expected, "{command}");
    }
}

/// A word per number, without digits, so lines do not fold by template.
fn word(i: usize) -> String {
    i.to_string()
        .bytes()
        .map(|b| (b'a' + (b - b'0')) as char)
        .collect()
}

fn hook(dir: &std::path::Path, agent: &str, event: Value) -> Value {
    let output = assert_cmd::Command::new(assert_cmd::cargo::cargo_bin!("scopelet"))
        .env("SCOPELET_CONFIG_DIR", dir.join("config"))
        .env("SCOPELET_CACHE_DIR", dir.join("cache"))
        .args(["hook", agent])
        .write_stdin(event.to_string())
        .output()
        .unwrap();
    assert!(output.status.success());
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn codex_rewrites_carry_the_profile_budget() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("big.rs"), "fn x() {}\n".repeat(4000)).unwrap();
    std::fs::write(dir.path().join("mid.rs"), "fn x() {}\n".repeat(1000)).unwrap();
    let command = |line: &str| {
        let event = json!({"hook_event_name":"PreToolUse","tool_name":"Bash","cwd":dir.path(),"tool_input":{"command":line}});
        hook(dir.path(), "codex", event)["hookSpecificOutput"]["updatedInput"]["command"]
            .as_str()
            .map(str::to_owned)
    };
    assert!(
        command("cargo test")
            .unwrap()
            .contains("--profile tests -- ")
    );
    assert!(
        command("rg needle src")
            .unwrap()
            .contains("--profile search -- ")
    );
    assert!(
        command("cat big.rs")
            .unwrap()
            .contains("--profile file-read -- ")
    );
    // A 10 KB source read is below the FileRead threshold: it stays native.
    assert_eq!(command("cat mid.rs"), None);
    // A literal tilde inside a revision and a backslash in a double-quoted
    // pattern read the same in every shell: both are wrapped, words intact.
    let revision = command("git diff HEAD~1").unwrap();
    assert!(
        revision.ends_with("--profile git -- 'git' 'diff' 'HEAD~1'"),
        "{revision}"
    );
    let pattern = command("rg \"\\d+\" src").unwrap();
    assert!(
        pattern.ends_with("--profile search -- 'rg' '\\d+' 'src'"),
        "{pattern}"
    );
    assert_eq!(command("git diff ~/x"), None);
}

#[test]
fn claude_keeps_ordinary_source_reads_whole_and_compresses_large_ones() {
    let dir = tempfile::tempdir().unwrap();
    let event = |command: &str, stdout: String| json!({"hook_event_name":"PostToolUse","tool_name":"Bash","tool_input":{"command":command},"tool_response":{"stdout":stdout,"stderr":"","interrupted":false,"isImage":false}});
    let source: String = (0..300)
        .map(|i| format!("    let value_{i} = compute({i});\n"))
        .collect();
    assert!(source.len() > 8192 && source.len() < 16384);
    assert_eq!(
        hook(
            dir.path(),
            "claude",
            event("cat src/lib.rs", source.clone())
        ),
        json!({})
    );
    // A read in pieces is a file read too: it stays whole below 32 KiB.
    for command in [
        "sed -n 1,150p src/lib.rs; sed -n 150,300p src/lib.rs",
        "cat src/lib.rs src/main.rs",
        "nl -ba src/lib.rs | sed -n 1,300p",
    ] {
        assert_eq!(
            hook(dir.path(), "claude", event(command, source.clone())),
            json!({}),
            "{command}"
        );
    }
    // The same bytes from a test run are compressed to the tests budget.
    let replaced = hook(dir.path(), "claude", event("cargo test", source.clone()));
    let stdout = replaced["hookSpecificOutput"]["updatedToolOutput"]["stdout"]
        .as_str()
        .unwrap();
    assert!(stdout.len() <= 4096, "{}", stdout.len());
    // A search keeps up to its larger budget.
    let log: String = (0..2000)
        .map(|i| format!("src/{}.rs: hit {}\n", word(i), word(i * 7)))
        .collect();
    let replaced = hook(dir.path(), "claude", event("rg hit src", log));
    let stdout = replaced["hookSpecificOutput"]["updatedToolOutput"]["stdout"]
        .as_str()
        .unwrap();
    assert!(
        stdout.len() > 4096 && stdout.len() <= 8192,
        "{}",
        stdout.len()
    );
}

#[test]
fn run_auto_accepts_a_byte_budget() {
    let dir = tempfile::tempdir().unwrap();
    let lines: String = (0..3000)
        .map(|i| format!("line {} ready\n", word(i)))
        .collect();
    let file = dir.path().join("lines.txt");
    std::fs::write(&file, lines).unwrap();
    let script = format!("cat {}", file.display());
    for (budget, limit) in [("1024", 1024), ("16384", 16384)] {
        let output = assert_cmd::Command::new(assert_cmd::cargo::cargo_bin!("scopelet"))
            .args(["--cache-dir"])
            .arg(dir.path())
            .args([
                "run",
                "--auto",
                "--max-bytes",
                budget,
                "--",
                "/bin/sh",
                "-c",
                &script,
            ])
            .output()
            .unwrap();
        assert!(output.status.success());
        assert!(output.stdout.starts_with(b"[scopelet v5 "));
        assert!(output.stdout.len() <= limit && output.stdout.len() > limit / 2);
    }
}

/// A word like `error` in source code is not an outcome: a file read fills
/// its budget with the file instead of stopping where a log's evidence would.
#[test]
fn a_file_read_is_not_ranked_by_diagnostic_words() {
    use scopelet::compress;
    let dir = tempfile::tempdir().unwrap();
    let mut source: String = (0..1500)
        .map(|i| format!("    let {} = compute_{}();\n", word(i), word(i + 7)))
        .collect();
    source.insert_str(
        source.len() / 2,
        "    let message = \"errors are reported here\";\n",
    );
    let read = compress::automatic_decision(
        source.as_bytes(),
        Some(dir.path().into()),
        Some(Profile::FileRead),
        None,
    )
    .map(|(view, _)| view)
    .unwrap();
    assert!(
        read.len() > 14_000 && read.len() <= 16_384,
        "{}",
        read.len()
    );
    // The same bytes and budget as a command's output stop at the evidence.
    let output = compress::automatic_decision(
        source.as_bytes(),
        Some(dir.path().into()),
        None,
        Some(16_384),
    )
    .map(|(view, _)| view)
    .unwrap();
    assert!(output.len() < 8_000, "{}", output.len());
}

/// Recognition must never widen what a wrapped command can do: no option
/// that writes a file, runs another program or waits forever.
#[test]
fn options_that_write_run_or_wait_are_never_recognized() {
    for command in [
        "git -c core.fsmonitor=/tmp/x status",
        "git -c diff.external=/tmp/evil diff",
        "git diff --output=/tmp/out",
        "git log -p --output /tmp/out",
        "git grep -O vim needle",
        "git grep -Ovim needle",
        "git grep --open-files-in-pager=vim needle",
        "tree -o /tmp/out",
        "tree -o/tmp/out",
        // In a cluster of short options too.
        "tree -ao /tmp/out",
        "git grep -nO needle",
        "git grep -inOvim needle",
        "tail -fn5 build.log",
        "tail -Fq build.log",
        "docker logs -tf api",
        "kubectl logs -fp api",
        // getopt_long and Git accept any unique prefix of a long option.
        "git grep --open=vim needle",
        "git grep --open-files vim needle",
        "git log -p --out=/tmp/out",
        "tail --fol build.log",
        "tail --fol=name build.log",
        "tail --ret build.log",
        "rg --hostname-bin=/tmp/evil needle",
        "rg --hostname-bin /tmp/evil needle",
        // ripgrep starts a decompressor for each compressed file.
        "rg -z needle logs",
        "rg -iz needle logs",
        "rg --search-zip needle logs",
    ] {
        assert_eq!(profile(&args(command)), None, "{command}");
    }
    for command in [
        "uniq - /tmp/out",
        "uniq -c - out",
        "sort --compress-program=/tmp/evil",
        "sort --compress-program /tmp/evil",
        "tail -fn5",
        "sort --out=/tmp/out",
        "sort --o /tmp/out",
        "sort --compress-prog=/tmp/evil",
        "tail --fol",
        "rg --hostname-bin=/tmp/evil needle",
        "rg -z needle",
    ] {
        assert_eq!(
            scopelet::commands::filter(&args(command)),
            None,
            "{command}"
        );
    }
    assert!(!scopelet::commands::safe_env("PYTHONWARNINGS"));
    // A foreign target makes `go test` run `go_$GOOS_$GOARCH_exec`.
    assert!(!scopelet::commands::safe_env("GOOS"));
    assert!(!scopelet::commands::safe_env("GOARCH"));
    assert!(scopelet::commands::safe_env("CGO_ENABLED"));
    // Still recognized: the ordinary forms.
    for command in [
        "git -C repo log -p",
        "tree -L 2",
        "tail -n 5 build.log",
        "docker logs -t api",
        // Options of their own that merely share letters with an unsafe one.
        "git diff --text",
        "git diff --output-indicator-new=+",
        "git log -p --oneline",
        "rg --pretty needle",
        // For grep, `-z` is a line terminator, not a decompressor.
        "grep -z needle file",
    ] {
        assert!(profile(&args(command)).is_some(), "{command}");
    }
    assert!(scopelet::commands::filter(&args("uniq -c")).is_some());
    assert!(scopelet::commands::filter(&args("sort --reverse")).is_some());
    assert!(scopelet::commands::filter(&args("sort --rev -k2")).is_some());
}

/// The file-read threshold belongs to the compressor, not only to hooks:
/// `run --auto --profile file-read` and `compress --profile file-read` keep an
/// ordinary source read whole too.
#[test]
fn the_file_read_threshold_applies_wherever_the_profile_is_given() {
    use scopelet::compress;
    let dir = tempfile::tempdir().unwrap();
    let source: String = (0..300)
        .map(|i| format!("    let {} = {};\n", word(i), i))
        .collect();
    assert!(source.len() > 4096 && source.len() < 16_384);
    let kept = compress::automatic_decision(
        source.as_bytes(),
        Some(dir.path().into()),
        Some(Profile::FileRead),
        None,
    )
    .map(|(view, _)| view)
    .unwrap();
    assert_eq!(kept.as_ref(), source.as_bytes());
    let file = dir.path().join("x.rs");
    std::fs::write(&file, &source).unwrap();
    let output = assert_cmd::Command::new(assert_cmd::cargo::cargo_bin!("scopelet"))
        .arg("--cache-dir")
        .arg(dir.path())
        .args([
            "run",
            "--auto",
            "--profile",
            "file-read",
            "--",
            "head",
            "-n",
            "300",
        ])
        .arg(&file)
        .output()
        .unwrap();
    assert_eq!(output.stdout, source.as_bytes());
    // Without the profile the same bytes are an ordinary output.
    let compressed =
        compress::automatic_decision(source.as_bytes(), Some(dir.path().into()), None, None)
            .map(|(view, _)| view)
            .unwrap();
    assert!(compressed.len() < source.len());
}

/// `-f` stops unittest at the first failure; it is pytest that loops with it.
#[test]
fn an_option_is_read_as_the_module_it_is_given_to_does() {
    for (command, expected) in [
        ("python3 -m unittest discover -f", Some(Profile::Tests)),
        ("uv run python -m unittest -f", Some(Profile::Tests)),
        ("python3 -m pytest -f", None),
        ("uv run python -m pytest -f", None),
    ] {
        assert_eq!(profile(&args(command)), expected, "{command}");
    }
}

/// The variable the skill names the binary by is Scopelet as well, where it is
/// the program.
#[test]
fn scopelet_is_recognized_behind_its_variable() {
    for command in [
        "\"$SCOPELET_BIN\" expand last --find x",
        "$SCOPELET_BIN expand last",
        "cd a && \"${SCOPELET_BIN}\" expand last",
        "\"${SCOPELET_BIN:-scopelet}\" expand last | head",
    ] {
        assert!(invokes_wrapper(command), "{command}");
    }
    assert!(!invokes_wrapper("echo \"$SCOPELET_BIN\""));
}

/// The pattern of a `case` arm runs nothing: it may be a path or a name.
#[test]
fn a_case_pattern_is_no_program() {
    for (command, expected) in [
        (
            "case \"$PWD\" in\n  */client-portal) echo a ;;\n  *) make x ;;\nesac",
            "echo",
        ),
        (
            "case $x in\n(client-portal|other)\n  true\n  ;;\nsecond-client) ls;;\nesac; date",
            "true",
        ),
        (
            "case $x in client-portal) case $y in secret) ;; esac ;& other) date ;; esac",
            "date",
        ),
        ("case $x in a) (client-portal; ls) ;; esac", "client-portal"),
        ("case $x in a) true; esac\ncargo test", "cargo"),
    ] {
        assert_eq!(program(command).as_deref(), Some(expected), "{command}");
    }
}
