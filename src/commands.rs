//! The deliberately small noninteractive command grammar shared by integrations.
use std::path::Path;

/// What a recognized command produces, which sets how much of it a
/// compact view keeps.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum Profile {
    /// Builds, tests, linters and type checkers: the outcome and its evidence.
    Tests,
    /// Searches and listings.
    Search,
    Git,
    /// Reading a file or a slice of one.
    FileRead,
    /// Service and container logs.
    Logs,
    /// Package installs: errors, warnings and the closing summary.
    Install,
}

impl Profile {
    /// The name `run --auto --profile` takes.
    pub fn name(self) -> &'static str {
        match self {
            Self::Tests => "tests",
            Self::Search => "search",
            Self::Git => "git",
            Self::FileRead => "file-read",
            Self::Logs => "logs",
            Self::Install => "install",
        }
    }
    /// Byte target of a compact view of this output.
    pub fn budget(self) -> usize {
        match self {
            Self::Tests => 4 * 1024,
            Self::Search | Self::Git | Self::Logs => 8 * 1024,
            Self::FileRead => 16 * 1024,
            Self::Install => 2 * 1024,
        }
    }
    /// Outputs up to this size stay byte-exact: a source file of ordinary
    /// size, or a few of them read together, is read whole.
    pub fn small(self) -> usize {
        match self {
            Self::FileRead => 32 * 1024,
            _ => crate::compress::SMALL,
        }
    }
}

fn name(arg: &str) -> &str {
    Path::new(arg)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(arg)
}

/// Scopelet itself, or another wrapper whose output is already shaped.
pub fn is_wrapper(args: &[String]) -> bool {
    args.first().is_some_and(|a| wrapper_program(a))
        || args.get(1).is_some_and(|a| wrapper_launcher(a))
}

/// The `scopelet` or `rtk` program, or the variable the skill names it by.
fn wrapper_program(word: &str) -> bool {
    matches!(name(word), "scopelet" | "rtk" | "$SCOPELET_BIN") || word.starts_with("${SCOPELET_BIN")
}

/// The skill's Node launcher, run as `node .../scopelet.mjs`.
fn wrapper_launcher(word: &str) -> bool {
    word.ends_with("scopelet.mjs")
}

/// The profile of the first recognized command in a command line, for hosts
/// that compress after the fact; None when it does not parse or names none.
pub fn classify(command: &str) -> Option<Profile> {
    crate::shell::parse(command)?
        .commands()
        .find_map(|simple| profile(&simple.argv))
}

/// `classify` for hosts that compress after the fact (Claude Code,
/// OpenCode): a line outside the strict grammar (`;`, newlines, `$`, globs)
/// is split on its operators, quotes respected, only to choose a profile,
/// never to run it. `cat`/`nl` of several files or with numbering options
/// read files here, so a code read in pieces keeps the file-read threshold.
pub fn classify_lenient(command: &str) -> Option<Profile> {
    if let Some(profile) = classify(command) {
        return Some(profile);
    }
    lenient_commands(command)
        .iter()
        .find_map(|argv| profile(argv).or_else(|| reads_files(argv)))
}

/// The program a command line runs, for the local journal: the first
/// recognized command's, else the first command's. A bare name of at most
/// 32 safe characters, never a path or an argument; `other` otherwise.
pub fn program(command: &str) -> Option<String> {
    let commands = lenient_commands(command);
    let argv = commands
        .iter()
        .find(|argv| profile(argv).is_some() || reads_files(argv).is_some())
        .or_else(|| commands.iter().find(|argv| name(&argv[0]) != "cd"))?;
    safe_program(argv)
}

/// `program` of an argument vector; `sh -c SCRIPT` is read as its script.
pub fn argv_program(args: &[String]) -> Option<String> {
    match args {
        [shell, flag, script] if matches!(name(shell), "sh" | "bash") && flag == "-c" => {
            program(script)
        }
        [] => None,
        _ => safe_program(args),
    }
}

fn safe_program(argv: &[String]) -> Option<String> {
    let program = name(argv.first()?);
    let safe = (1..=32).contains(&program.len())
        && program
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b));
    Some(if safe { program } else { "other" }.to_owned())
}

/// `cat`/`nl` of one or more files, with numbering options only.
fn reads_files(args: &[String]) -> Option<Profile> {
    let mut files = 0;
    let mut rest = args[1..].iter();
    match name(&args[0]) {
        "cat" => {
            for arg in rest {
                match arg.strip_prefix('-') {
                    Some(flags)
                        if !flags.is_empty() && flags.chars().all(|c| "nbsv".contains(c)) => {}
                    Some(_) => return None,
                    None => files += 1,
                }
            }
        }
        "nl" => {
            // Numbering options, each with its value (`-b a` or `-ba`).
            const VALUED: [&str; 6] = ["-b", "-w", "-n", "-s", "-v", "-i"];
            while let Some(arg) = rest.next() {
                if VALUED.contains(&arg.as_str()) {
                    rest.next()?;
                } else if !arg.starts_with('-') {
                    files += 1;
                } else if !arg.get(..2).is_some_and(|o| VALUED.contains(&o)) {
                    return None;
                }
            }
        }
        _ => return None,
    }
    (files > 0).then_some(Profile::FileRead)
}

/// A reserved word in front of a command.
fn leads(word: &str) -> bool {
    matches!(
        word,
        "do" | "then" | "else" | "elif" | "if" | "while" | "until" | "!" | "{" | "time"
    )
}

/// The simple commands of a command line, split on `;`, `&`, `|` and
/// newlines outside quotes, without redirections or leading assignments.
/// Words keep `$`, globs and the like as literal text: this reading only
/// names what runs.
pub(crate) fn lenient_commands(command: &str) -> Vec<Vec<String>> {
    let mut commands: Vec<Vec<String>> = Vec::new();
    let mut words: Vec<String> = Vec::new();
    let mut word = String::new();
    let mut started = false;
    let mut chars = command.chars().peekable();
    // The open `case`s: whether each is at the pattern of an arm, which is data.
    let mut cases: Vec<bool> = Vec::new();
    let finish = |words: &mut Vec<String>, word: &mut String, started: &mut bool| {
        if *started {
            words.push(std::mem::take(word));
            *started = false;
        }
    };
    let end = |commands: &mut Vec<Vec<String>>, words: &mut Vec<String>| {
        let mut argv: Vec<String> = Vec::new();
        let mut skip = false;
        let mut header = false;
        for word in words.drain(..) {
            if std::mem::take(&mut skip) || header {
                continue;
            }
            // Compound syntax: `for f in a b; do cat "$f"; done` runs `cat`.
            // A reserved word leading a command is not its program; a loop
            // or case header and a closing word run nothing themselves.
            if argv.is_empty() {
                if leads(&word) {
                    continue;
                }
                if matches!(
                    word.as_str(),
                    "for" | "select" | "case" | "done" | "fi" | "esac" | "}"
                ) {
                    header = true;
                    continue;
                }
            }
            // `>`, `2>`, `>>`, `<` alone take the next word as their target;
            // `2>&1`, `>/dev/null` carry it.
            let redirect = word.trim_start_matches(|c: char| c.is_ascii_digit() || c == '&');
            if redirect.starts_with(['<', '>']) {
                skip = redirect.trim_start_matches(['<', '>', '&']).is_empty();
                continue;
            }
            let assignment = argv.is_empty()
                && word.split_once('=').is_some_and(|(n, _)| {
                    !n.is_empty() && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                });
            if !assignment {
                argv.push(word);
            }
        }
        if !argv.is_empty() {
            commands.push(argv);
        }
    };
    while let Some(c) = chars.next() {
        match c {
            ' ' | '\t' => finish(&mut words, &mut word, &mut started),
            '\'' | '"' => {
                started = true;
                while let Some(inner) = chars.next() {
                    if inner == c {
                        break;
                    }
                    // Between double quotes `\"` is a character, not the end.
                    match (c, inner, chars.peek()) {
                        ('"', '\\', Some(&next)) if matches!(next, '"' | '\\' | '$' | '`') => {
                            word.push(next);
                            chars.next();
                        }
                        _ => word.push(inner),
                    }
                }
            }
            // A comment: its apostrophes open no quote.
            '#' if !started => while chars.next_if(|c| *c != '\n').is_some() {},
            '\\' => {
                started = true;
                match chars.next() {
                    Some('\n') | None => {}
                    Some(next) => word.push(next),
                }
            }
            ';' | '&' | '|' | '\n' | '\r' | '(' | ')' => {
                // `2>&1` and `&>` are redirections, not separators.
                if c == '&' && (word.ends_with('>') || chars.peek() == Some(&'>')) {
                    word.push(c);
                    started = true;
                    continue;
                }
                finish(&mut words, &mut word, &mut started);
                let first = words.iter().find(|word| !leads(word));
                match first.map(String::as_str) {
                    Some("esac") => drop(cases.pop()),
                    _ if cases.last() == Some(&true) => {
                        words.clear();
                        *cases.last_mut().unwrap() = c != ')';
                    }
                    Some("case") => cases.push(c != ')'),
                    _ => {}
                }
                end(&mut commands, &mut words);
                // `;;`, `;&` and `;;&` end an arm.
                if c == ';' && chars.next_if(|c| matches!(c, ';' | '&')).is_some() {
                    chars.next_if_eq(&'&');
                    if let Some(pattern) = cases.last_mut() {
                        *pattern = true;
                    }
                }
            }
            c => {
                word.push(c);
                started = true;
            }
        }
    }
    finish(&mut words, &mut word, &mut started);
    end(&mut commands, &mut words);
    commands
}

/// Whether a command line runs Scopelet or another output wrapper, whose
/// output is already shaped. A line outside the parsed subset is split
/// leniently into its commands: a wrapper is the program one of them runs,
/// never a word among its arguments (`rg rtk src/*.rs` runs `rg`).
pub fn invokes_wrapper(command: &str) -> bool {
    match crate::shell::parse(command) {
        Some(script) => script.commands().any(|simple| is_wrapper(&simple.argv)),
        None => lenient_commands(command)
            .iter()
            .any(|argv| is_wrapper(argv)),
    }
}

/// The host a hook command written by `install` serves:
/// `SCOPELET_CONFIG_DIR=... .../scopelet hook HOST`, whatever the directory
/// and the binary's path. None for any other command, one that merely runs a
/// program named scopelet included.
pub(crate) fn installed_hook(command: &str) -> Option<String> {
    if !command.starts_with("SCOPELET_CONFIG_DIR=") {
        return None;
    }
    match lenient_commands(command).as_slice() {
        [argv] => match argv.as_slice() {
            [program, hook, host] if name(program) == "scopelet" && hook == "hook" => {
                Some(host.clone())
            }
            _ => None,
        },
        _ => None,
    }
}

/// Tools run through `npx`, `bunx`, `pnpm exec` or `uv run` that are known
/// to finish on their own and report an outcome.
fn known_tool(args: &[String]) -> bool {
    let second = args.get(1).map(String::as_str).unwrap_or("");
    let has = |flag: &str| args.iter().any(|a| a == flag);
    match args.first().map(|a| name(a)) {
        Some("jest" | "eslint" | "mypy") => true,
        Some("ruff") => !ruff_watches(args),
        // `-w` watches (for jest it is a worker count). The compiler reads its
        // options in any case, behind one dash or two.
        Some("tsc") => !args.iter().any(|a| {
            let option = a.trim_start_matches('-').to_ascii_lowercase();
            a.starts_with('-') && matches!(option.as_str(), "w" | "watch")
        }),
        Some("pytest") => !pytest_loops(args),
        // `uv run python -m pytest`: the module, as for a bare `python`.
        Some("python" | "python3") => {
            second == "-m"
                && matches!(
                    args.get(2).map(String::as_str),
                    Some("pytest" | "unittest" | "mypy")
                )
                && !(has("pytest") && pytest_loops(args))
        }
        Some("vitest") => second == "run",
        Some("prettier") => has("--check"),
        // `--ui`, `--ui-port`/`--ui-host` (UI mode) and `--debug` open a
        // window and wait for it.
        Some("playwright") => {
            second == "test"
                && !args.iter().any(|a| {
                    a == "--debug"
                        || a == "--ui"
                        || a.starts_with("--ui-")
                        || a.starts_with("--ui=")
                })
        }
        _ => false,
    }
}

/// Ruff's `-w` is short for `--watch`, alone or in a cluster; what follows
/// `-o` is the name of its output file.
fn ruff_watches(args: &[String]) -> bool {
    args.iter().any(|a| {
        a.strip_prefix('-')
            .filter(|cluster| !cluster.starts_with('-'))
            .is_some_and(|cluster| cluster.chars().take_while(|&c| c != 'o').any(|c| c == 'w'))
    })
}

/// `go test -fuzz` runs until it is interrupted, unless `-fuzztime` ends it.
/// What follows `--` or `-args` is for the test itself.
fn go_fuzzes(args: &[String]) -> bool {
    let ends = |a: &&String| matches!(a.as_str(), "--" | "-args" | "--args");
    let has = |option: &str| {
        args.iter().take_while(|a| !ends(a)).any(|a| {
            let name = a.strip_prefix("--").or_else(|| a.strip_prefix('-'));
            let name = name.map(|n| n.strip_prefix("test.").unwrap_or(n));
            name.is_some_and(|n| n.split('=').next() == Some(option))
        })
    };
    has("fuzz") && !has("fuzztime")
}

/// Whether a Gradle or Maven line runs an application (`bootRun`,
/// `:app:run`, `spring-boot:run`, `quarkus:dev`), which may never end, or a
/// test that waits for a debugger.
fn runs_application(args: &[String]) -> bool {
    args.iter().any(|a| {
        matches!(
            a.rsplit(':').next(),
            Some("run" | "bootRun" | "dev" | "quarkusDev")
        ) || a == "--debug-jvm"
            || a.starts_with("-Dmaven.surefire.debug")
            || a.starts_with("-Dmaven.failsafe.debug")
    })
}

/// Whether a Python script and its arguments start a server or a console
/// (`manage.py runserver`, `server.py`, `main.py --reload`): it never ends, and
/// what it prints would be held back until then.
fn python_serves(args: &[String]) -> bool {
    let script = args.first().map_or("", |a| name(a));
    matches!(
        script,
        "app.py" | "server.py" | "serve.py" | "wsgi.py" | "asgi.py" | "worker.py" | "bot.py"
    ) || args[1..].iter().any(|a| {
        matches!(
            a.as_str(),
            "runserver"
                | "runserver_plus"
                | "serve"
                | "shell"
                | "shell_plus"
                | "dbshell"
                | "worker"
                | "--serve"
                | "--reload"
        )
    })
}

/// pytest's `-f` (`--looponfail`) reruns failing tests until interrupted,
/// alone or in a cluster (`-xf`), and `--trace` opens a debugger. A letter
/// after one of pytest's options that take a value (`-rf`, `-kfoo`) is that
/// value, not `-f`.
fn pytest_loops(args: &[String]) -> bool {
    args.iter().any(|a| {
        a == "--trace"
            || a.strip_prefix('-')
                .filter(|cluster| !cluster.starts_with('-'))
                .is_some_and(|cluster| {
                    cluster
                        .chars()
                        .take_while(|c| !"rkmpcoWnN".contains(*c))
                        .any(|c| c == 'f')
                })
    })
}

/// A watch or loop mode under any of its spellings: `--watch`, `--watch=…`,
/// `--watchAll`, `--watch-path`, Gradle's `--continuous`, pytest's
/// `--looponfail`. The command never ends on its own.
/// Jest's `--watchAll=false` turns watching off. `--watch=false` does not
/// for every tool (`node --test --watch=false` still watches), so it stays
/// a watch.
fn watches(arg: &str) -> bool {
    if arg == "--watchAll=false" {
        return false;
    }
    matches!(arg, "--watch" | "--continuous" | "--looponfail")
        || ["--watch=", "--watchAll", "--watch-path"]
            .iter()
            .any(|prefix| arg.starts_with(prefix))
}

/// The command `uv run` runs: its arguments after uv's own options
/// (`--no-project`, `--with PKG`, `--python 3.12`, ...).
fn uv_run_tool(args: &[String]) -> &[String] {
    const VALUED: &[&str] = &[
        "--with",
        "--with-editable",
        "--with-requirements",
        "--python",
        "-p",
        "--project",
        "--directory",
        "--extra",
        "--group",
        "--package",
        "--env-file",
        "--index",
        "--default-index",
    ];
    let mut i = 0;
    while let Some(arg) = args.get(i) {
        if arg == "--" {
            return &args[i + 1..];
        }
        if !arg.starts_with('-') {
            break;
        }
        i += if VALUED.contains(&arg.as_str()) { 2 } else { 1 };
    }
    &args[i.min(args.len())..]
}

/// `-f`/`-F` (alone or in a cluster such as `-fn5`) or `--follow`: the
/// command never ends on its own.
fn follows(args: &[String]) -> bool {
    has_flag(args, &['f', 'F'], &["follow", "retry"])
}

pub fn profile(args: &[String]) -> Option<Profile> {
    let name = name(args.first()?);
    let second = args.get(1).map(String::as_str).unwrap_or("");
    let has = |flag: &str| args.iter().any(|a| a == flag);
    if is_wrapper(args)
        || args
            .iter()
            .any(|a| matches!(a.as_str(), "--pdb" | "--interactive") || watches(a))
    {
        return None;
    }
    let tests = Some(Profile::Tests);
    let install = Some(Profile::Install);
    match name {
        "pip" | "pip3" if second == "install" => install,
        "bundle" if second == "install" => install,
        "brew" if matches!(second, "install" | "upgrade") => install,
        "uv" if second == "sync"
            || (second == "pip" && args.get(2).is_some_and(|a| a == "install")) =>
        {
            install
        }
        "cargo" => match second {
            "test" | "check" | "clippy" | "build" | "nextest" | "doc" => tests,
            "fmt" if has("--check") => tests,
            _ => None,
        },
        "python" | "python3" => {
            if has("-i") {
                None
            } else if second == "-m" && args.get(2).is_some_and(|a| a == "pip") {
                args.get(3)
                    .is_some_and(|a| a == "install")
                    .then_some(Profile::Install)
            } else if second == "-m" {
                (matches!(
                    args.get(2).map(String::as_str),
                    Some("pytest" | "unittest" | "mypy")
                ) && !(has("pytest") && pytest_loops(args)))
                .then_some(Profile::Tests)
            } else {
                (second.ends_with(".py") && !python_serves(&args[1..])).then_some(Profile::Tests)
            }
        }
        "pytest" if pytest_loops(args) => None,
        "pytest" | "mypy" => tests,
        "ruff" if ruff_watches(args) => None,
        "ruff" if matches!(second, "check" | "format") && (second == "check" || has("--check")) => {
            tests
        }
        "npm" | "pnpm" | "yarn" if !has("-i") => {
            if name == "pnpm" && second == "exec" {
                return known_tool(&args[2..]).then_some(Profile::Tests);
            }
            // `yarn <bin>` runs a package binary, like `npx`.
            if name == "yarn" && known_tool(&args[1..]) {
                return tests;
            }
            if matches!(second, "install" | "i" | "ci" | "add") {
                return install;
            }
            let script = if second == "run" {
                args.get(2).map(String::as_str).unwrap_or("")
            } else {
                second
            };
            matches!(script, "test" | "build" | "lint" | "typecheck").then_some(Profile::Tests)
        }
        // `-y`/`--yes` only skips npx's install prompt.
        "npx" if matches!(second, "-y" | "--yes") => {
            known_tool(&args[2..]).then_some(Profile::Tests)
        }
        "npx" | "bunx" => known_tool(&args[1..]).then_some(Profile::Tests),
        "uv" if second == "run" => known_tool(uv_run_tool(&args[2..])).then_some(Profile::Tests),
        "bun" if second == "test" => tests,
        "bun" if matches!(second, "install" | "i" | "add") => install,
        "make" if matches!(second, "test" | "check" | "build" | "lint") => tests,
        "go" if second == "test" && go_fuzzes(args) => None,
        "go" if matches!(second, "test" | "build" | "vet") => tests,
        // Gradle's `-t` is `--continuous`.
        "gradle" | "gradlew" if has("-t") => None,
        // What follows `dotnet run` is the application's.
        "dotnet" => matches!(second, "test" | "build").then_some(Profile::Tests),
        "gradle" | "gradlew" | "mvn" | "mvnw" if runs_application(&args[1..]) => None,
        "gradle" | "gradlew" | "mvn" | "mvnw"
            if args[1..]
                .iter()
                .any(|a| matches!(a.as_str(), "test" | "build" | "check" | "verify")) =>
        {
            tests
        }
        "node"
            if second == "--test"
                && !args.iter().any(|a| a.starts_with("--inspect") || a == "-i") =>
        {
            tests
        }
        "rg" if args.len() >= 2 && !rg_runs_program(args) => Some(Profile::Search),
        "grep" if args.len() >= 3 => Some(Profile::Search),
        "find"
            if !args.iter().any(|a| {
                matches!(
                    a.as_str(),
                    "-delete" | "-exec" | "-execdir" | "-ok" | "-okdir" | "-fls"
                ) || a.starts_with("-fprint")
            }) =>
        {
            Some(Profile::Search)
        }
        "ls" if args[1..]
            .iter()
            .any(|a| a.starts_with('-') && !a.starts_with("--") && a.contains('R')) =>
        {
            Some(Profile::Search)
        }
        // `-o FILE`, or `o` in a cluster (`-ao FILE`), writes the listing to
        // a file.
        "tree" if !has_flag(args, &['o'], &[]) => Some(Profile::Search),
        "git" => {
            // Options before the subcommand: `-p`/`--paginate` there starts a
            // pager and `-c` can name a program (`core.fsmonitor`,
            // `diff.external`), so only `--no-pager` and `-C DIR` are allowed.
            let mut rest = &args[1..];
            while let Some(first) = rest.first() {
                match first.as_str() {
                    "--no-pager" => rest = &rest[1..],
                    "-C" if rest.len() > 1 => rest = &rest[2..],
                    _ => break,
                }
            }
            let command = rest.first().map(String::as_str).unwrap_or("");
            // Options that run a program, start a pager or write a file.
            // `--text` is an option of its own, not short for `--textconv`.
            let unsafe_option = |a: &String| {
                (a != "--text"
                    && long_option(
                        a,
                        &[
                            "paginate",
                            "ext-diff",
                            "textconv",
                            "interactive",
                            "output",
                            "open-files-in-pager",
                        ],
                    ))
                    // `-O` opens a pager, also in a cluster (`-nO`); what
                    // follows an option with a value is that value.
                    || (command == "grep"
                        && a.starts_with('-')
                        && !a.starts_with("--")
                        && a[1..].split(['A', 'B', 'C', 'm', 'e', 'f']).next().unwrap().contains('O'))
            };
            if rest.iter().any(unsafe_option) {
                return None;
            }
            match command {
                "diff" | "log" | "show" | "status" | "blame" | "grep" => Some(Profile::Git),
                // A listing of tracked paths, folded by directory like `find`.
                "ls-files" => Some(Profile::Search),
                _ => None,
            }
        }
        "docker" | "kubectl" if second == "logs" && !follows(args) => Some(Profile::Logs),
        "gh" => gh(args),
        "jq" if args.len() >= 3 => Some(Profile::Logs),
        "cat" | "nl" if args.len() == 2 && !second.starts_with('-') => Some(Profile::FileRead),
        "head" | "tail"
            if args.len() >= 2 && !args[args.len() - 1].starts_with('-') && !follows(args) =>
        {
            Some(Profile::FileRead)
        }
        "sed" if args.len() >= 4 && filter(args).is_some() => Some(Profile::FileRead),
        _ => None,
    }
}

/// GitHub CLI reads that finish on their own with stdin closed: a named
/// run's log (`gh run view ID --log`, `--log-failed`, or with `--job ID`) and
/// a pull request's diff. `gh run view` without a run opens a picker, and
/// `--web` opens a browser.
fn gh(args: &[String]) -> Option<Profile> {
    /// Options of `gh run view` that take the next word as their value.
    const VALUED: &[&str] = &[
        "-R",
        "--repo",
        "-a",
        "--attempt",
        "-t",
        "--template",
        "-q",
        "--jq",
    ];
    if args
        .iter()
        .any(|a| a == "-w" || a == "--web" || a.starts_with("--web="))
    {
        return None;
    }
    match (args.get(1)?.as_str(), args.get(2)?.as_str()) {
        ("run", "view") => {
            let log = args.iter().any(|a| a == "--log" || a == "--log-failed");
            let mut named = false;
            let mut i = 3;
            while let Some(arg) = args.get(i) {
                let job = arg == "-j" || arg == "--job";
                named |= job || arg.starts_with("--job=") || !arg.starts_with('-');
                i += if job || VALUED.contains(&arg.as_str()) {
                    2
                } else {
                    1
                };
            }
            (log && named).then_some(Profile::Logs)
        }
        ("pr", "diff") => Some(Profile::Git),
        _ => None,
    }
}

/// Terms a command line names that its output is likely to contain: the
/// pattern of a search (`rg`, `grep`, `git grep`) and the filter of a test
/// run (`cargo test NAME`, `pytest -k EXPR`, `jest -t NAME`, `go test -run`).
/// Only literal text counts: a regular expression with operators names
/// nothing a line contains verbatim.
pub fn anchors(command: &str) -> Vec<String> {
    let Some(script) = crate::shell::parse(command) else {
        return Vec::new();
    };
    let mut terms: Vec<String> = Vec::new();
    for simple in script.commands() {
        for term in argv_anchors(&simple.argv) {
            if !terms.contains(&term) {
                terms.push(term);
            }
        }
    }
    terms
}

/// `anchors` of one argument vector; `sh -c SCRIPT` is read as its script.
pub fn argv_anchors(args: &[String]) -> Vec<String> {
    let Some(first) = args.first() else {
        return Vec::new();
    };
    if args.len() == 3 && matches!(name(first), "sh" | "bash") && args[1] == "-c" {
        return anchors(&args[2]);
    }
    let second = args.get(1).map(String::as_str).unwrap_or("");
    let found: Vec<String> = match name(first) {
        "rg" | "grep" | "egrep" | "fgrep" => search_patterns(&args[1..]),
        "git" => match args.iter().position(|a| a == "grep") {
            Some(at) => search_patterns(&args[at + 1..]),
            None => Vec::new(),
        },
        "cargo" if matches!(second, "test" | "nextest") => args[2..]
            .iter()
            .take_while(|a| *a != "--")
            .filter(|a| !a.starts_with('-') && *a != "run")
            .take(1)
            .cloned()
            .collect(),
        "go" if second == "test" => option_value(args, &["-run", "--run"]),
        _ if args.iter().any(|a| a == "-k") || args.iter().any(|a| a.starts_with("-k=")) => {
            // pytest -k "parse and not slow": the names, not the operators.
            option_value(args, &["-k"])
                .iter()
                .flat_map(|e| e.split(|c: char| c.is_whitespace() || "()".contains(c)))
                .filter(|w| !matches!(*w, "and" | "or" | "not" | ""))
                .map(str::to_owned)
                .collect()
        }
        _ => option_value(args, &["-t", "--testNamePattern", "--test-name-pattern"]),
    };
    found
        .into_iter()
        .flat_map(|p| literal(&p))
        .filter(|t| crate::session::ANCHOR_BYTES.contains(&t.len()))
        .collect()
}

/// The value of the first of these options: `-k EXPR` or `-k=EXPR`.
fn option_value(args: &[String], options: &[&str]) -> Vec<String> {
    for (i, arg) in args.iter().enumerate() {
        for option in options {
            if arg == option {
                return args.get(i + 1).cloned().into_iter().collect();
            }
            if let Some(value) = arg.strip_prefix(&format!("{option}=")) {
                return vec![value.to_owned()];
            }
        }
    }
    Vec::new()
}

/// The patterns of a `grep`/`rg` argument list: every `-e`/`--regexp`
/// value, else the first operand. Options known to take a value skip it.
fn search_patterns(args: &[String]) -> Vec<String> {
    const VALUED: &[&str] = &[
        "-A",
        "-B",
        "-C",
        "-m",
        "-g",
        "-t",
        "-T",
        "-f",
        "-j",
        "-M",
        "--glob",
        "--iglob",
        "--type",
        "--type-not",
        "--max-count",
        "--context",
        "--after-context",
        "--before-context",
        "--file",
        "--max-columns",
        "--threads",
        "--max-depth",
        "--include",
        "--exclude",
    ];
    let mut explicit = Vec::new();
    let mut operand = None;
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        if arg == "--" {
            operand = operand.or(args.get(i + 1).cloned());
            break;
        } else if arg == "-e" || arg == "--regexp" {
            explicit.extend(args.get(i + 1).cloned());
            i += 1;
        } else if let Some(value) = arg
            .strip_prefix("--regexp=")
            .or_else(|| arg.strip_prefix("-e"))
        {
            explicit.push(value.to_owned());
        } else if VALUED.contains(&arg) {
            i += 1;
        } else if !arg.starts_with('-') && operand.is_none() {
            operand = Some(arg.to_owned());
        }
        i += 1;
    }
    if explicit.is_empty() {
        operand.into_iter().collect()
    } else {
        explicit
    }
}

/// `anchors` of a search pattern given on its own (Claude Code's Grep tool).
pub fn pattern_anchors(pattern: &str) -> Vec<String> {
    literal(pattern)
        .into_iter()
        .filter(|t| crate::session::ANCHOR_BYTES.contains(&t.len()))
        .collect()
}

/// The literal alternatives of a pattern: itself when it has no regular
/// expression operator, its `|` branches when that is the only one, else
/// nothing. A `\.` or `\-` escape is read as the character.
fn literal(pattern: &str) -> Vec<String> {
    let pattern = pattern.replace("\\.", ".").replace("\\-", "-");
    if pattern.contains(['\\', '(', ')', '[', ']', '{', '}', '*', '+', '?', '^', '$']) {
        return Vec::new();
    }
    pattern
        .split('|')
        .filter(|p| !p.is_empty())
        .map(str::to_owned)
        .collect()
}

/// A command after a pipe that only reads its input and arguments.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Filter {
    /// It already bounds what reaches the agent (`head`, `tail`, `wc`,
    /// `grep -c`/`-l`/`-q`): wrapping the pipeline would add nothing.
    pub bounds_output: bool,
}

/// Whether `arg` is one of these long options, in full or abbreviated, with
/// or without `=VALUE`. `getopt_long` and Git's option parser accept any
/// unambiguous prefix (`sort --out=F` is `--output=F`), so a prefix counts as
/// every option it could stand for.
fn long_option(arg: &str, names: &[&str]) -> bool {
    arg.strip_prefix("--").is_some_and(|rest| {
        let name = rest.split('=').next().unwrap_or("");
        !name.is_empty() && names.iter().any(|full| full.starts_with(name))
    })
}

/// ripgrep options that run another program: a preprocessor for each file,
/// a command asked for the host name of hyperlinks, or the decompressors
/// `-z`/`--search-zip` starts (`gzip`, `xz`, ... from the PATH). For `grep`,
/// `-z` only changes the line terminator.
fn rg_runs_program(args: &[String]) -> bool {
    args.iter().any(|a| {
        ["--pre", "--hostname-bin"].iter().any(|option| {
            a.strip_prefix(option)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('='))
        })
    }) || (args.first().is_some_and(|program| name(program) == "rg")
        && has_flag(args, &['z'], &["search-zip"]))
}

/// Whether a short-flag cluster (`-il`) or a long flag names one of these. What
/// follows an option with a value in its cluster is that value (`-e'fix|chore'`).
fn has_flag(args: &[String], short: &[char], long: &[&str]) -> bool {
    let valued = match args.first().map(|program| name(program)) {
        Some("rg") => "ABCEMTdefgjmrt",
        Some("grep" | "egrep" | "fgrep") => "ABCDdefm",
        Some("sort") => "kStT",
        _ => "",
    };
    args.iter().skip(1).any(|a| {
        if a.starts_with("--") {
            long_option(a, long)
        } else {
            a.strip_prefix('-')
                .map(|cluster| cluster.split(|c| valued.contains(c)).next().unwrap_or(""))
                .is_some_and(|flags| flags.contains(short))
        }
    })
}

/// `sed -n` with a script that only prints (`10,20p`, `$p`, `/re/p`).
fn sed_prints_only(args: &[String]) -> bool {
    let script = match args.get(1..) {
        Some([flag, script, files @ ..]) if flag == "-n" => files
            .iter()
            .all(|f| !f.starts_with('-'))
            .then_some(script.as_str()),
        _ => None,
    };
    script.is_some_and(|script| {
        let address =
            |a: &str| a == "$" || (!a.is_empty() && a.bytes().all(|b| b.is_ascii_digit()));
        let Some(body) = script.strip_suffix('p') else {
            return false;
        };
        match body.split_once(',') {
            Some((a, b)) => address(a) && address(b),
            None => {
                address(body)
                    || (body.len() >= 2
                        && body.starts_with('/')
                        && body.ends_with('/')
                        && !body[1..body.len() - 1].contains('/'))
            }
        }
    })
}

/// A recognized read-only filter for the right side of a pipe; None for
/// anything that can write, execute or wait (`tee`, `xargs`, `awk`,
/// `sed` other than printing, `sort -o`, `tail -f`).
pub fn filter(args: &[String]) -> Option<Filter> {
    let name = name(args.first()?);
    let bounded = Filter {
        bounds_output: true,
    };
    let open = Filter {
        bounds_output: false,
    };
    match name {
        "head" | "wc" => Some(bounded),
        "tail" if !has_flag(args, &['f', 'F'], &["follow", "retry"]) => Some(bounded),
        "grep" | "egrep" | "fgrep" | "rg" if !rg_runs_program(args) => {
            let counts = has_flag(
                args,
                &['c', 'l', 'L', 'q'],
                &[
                    "count",
                    "files-with-matches",
                    "files-without-match",
                    "quiet",
                    "silent",
                ],
            );
            Some(Filter {
                bounds_output: counts,
            })
        }
        // `-o` writes a file and `--compress-program` runs one.
        "sort" if !has_flag(args, &['o'], &["output", "compress-program"]) => Some(open),
        // A second operand is an output file; `-` names standard input.
        "uniq"
            if args
                .iter()
                .skip(1)
                .filter(|a| *a == "-" || !a.starts_with('-'))
                .count()
                <= 1 =>
        {
            Some(open)
        }
        "cut" | "tr" | "nl" | "cat" | "jq" => Some(open),
        "sed" if sed_prints_only(args) => Some(open),
        _ => None,
    }
}

/// Literal environment assignments the hook may keep in front of a command:
/// display, locale and test knobs. Variables that can load or run another
/// program (`LD_PRELOAD`, `GIT_EXTERNAL_DIFF`, `PAGER`, `RUSTC_WRAPPER`,
/// `NODE_OPTIONS`, `PYTEST_ADDOPTS`, `GOFLAGS`, ...) leave the command native.
/// `GOOS` and `GOARCH` are among them: for a foreign target `go test` and
/// `go run` execute `go_$GOOS_$GOARCH_exec` from the PATH.
pub fn safe_env(name: &str) -> bool {
    matches!(
        name,
        "CI" | "NO_COLOR"
            | "FORCE_COLOR"
            | "CLICOLOR"
            | "TERM"
            | "COLUMNS"
            | "LANG"
            | "TZ"
            | "RUST_BACKTRACE"
            | "RUST_LOG"
            | "RUST_TEST_THREADS"
            | "RUST_MIN_STACK"
            | "CARGO_TERM_COLOR"
            | "CARGO_INCREMENTAL"
            | "PYTHONUNBUFFERED"
            | "PYTHONDONTWRITEBYTECODE"
            | "PYTHONHASHSEED"
            | "NODE_ENV"
            | "CGO_ENABLED"
    ) || name.starts_with("LC_")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(command: &str) -> Vec<String> {
        command.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn filters_are_read_only_and_say_whether_they_bound_output() {
        for (command, bounds) in [
            ("head -n 5", true),
            ("tail -20", true),
            ("wc -l", true),
            ("grep -c x", true),
            ("grep -il x", true),
            ("rg --count x", true),
            ("grep -v Compiling", false),
            ("rg -n x", false),
            ("sort -u", false),
            ("uniq -c", false),
            ("cut -d: -f1", false),
            ("jq .name", false),
            ("sed -n 10,20p", false),
            ("sed -n $p", false),
            ("sed -n /error/p", false),
            // Letters of a pattern written behind its option are no options.
            ("rg -efix|chore", false),
            ("grep -ie lock", false),
            ("grep -ielock", false),
            ("grep -ce lock", true),
        ] {
            assert_eq!(
                filter(&args(command)),
                Some(Filter {
                    bounds_output: bounds
                }),
                "{command}"
            );
        }
        for command in [
            "tail -f",
            "tail --follow=name",
            "tee log",
            "xargs rm",
            "awk 1",
            "sed s/a/b/",
            "sed -n 1p -i",
            "sed -n 1w",
            "sed -n /a/b/p",
            "sort -o out",
            "sort -uo out",
            "rg -nz x",
            "sort --output=out",
            "uniq in out",
            "rg --pre cat x",
            "less",
        ] {
            assert_eq!(filter(&args(command)), None, "{command}");
        }
    }

    #[test]
    fn anchors_are_the_literal_terms_a_command_names() {
        for (command, expected) in [
            ("rg -n parse_header src", vec!["parse_header"]),
            ("rg -g '*.rs' -C 3 HttpClient", vec!["HttpClient"]),
            (
                "grep -rn -e timeout -e retry_after .",
                vec!["timeout", "retry_after"],
            ),
            (
                "git grep -n 'connect|reconnect'",
                vec!["connect", "reconnect"],
            ),
            ("rg 'fn \\w+\\('", vec![]),
            ("rg 'config\\.yaml'", vec!["config.yaml"]),
            (
                "cargo test parses_headers -- --nocapture",
                vec!["parses_headers"],
            ),
            ("cargo test", vec![]),
            (
                "pytest -k 'login and not slow' tests",
                vec!["login", "slow"],
            ),
            (
                "npx jest -t 'renders the header'",
                vec!["renders the header"],
            ),
            ("go test ./... -run TestParse", vec!["TestParse"]),
            ("cd sub && rg needle_one", vec!["needle_one"]),
            ("ls -la", vec![]),
            ("rg ab", vec![]),
            ("rg -n -e'fix|chore' src", vec!["fix", "chore"]),
        ] {
            assert_eq!(anchors(command), expected, "{command}");
        }
        let wrapped: Vec<String> = ["/bin/sh", "-c", "rg -n parse_header src"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(argv_anchors(&wrapped), ["parse_header"]);
    }

    #[test]
    fn only_display_locale_and_test_knobs_are_safe_assignments() {
        for name in [
            "CI",
            "RUST_BACKTRACE",
            "LC_ALL",
            "NO_COLOR",
            "PYTHONUNBUFFERED",
        ] {
            assert!(safe_env(name), "{name}");
        }
        for name in [
            "LD_PRELOAD",
            "DYLD_INSERT_LIBRARIES",
            "GIT_EXTERNAL_DIFF",
            "PAGER",
            "RUSTC_WRAPPER",
            "NODE_OPTIONS",
            "PYTEST_ADDOPTS",
            "GOFLAGS",
            "BASH_ENV",
            "PATH",
        ] {
            assert!(!safe_env(name), "{name}");
        }
    }
}
