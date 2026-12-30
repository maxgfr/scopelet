use anyhow::{Context, Result, ensure};
use clap::{Parser, Subcommand};
use scopelet::{
    compress, integration,
    model::*,
    pipeline, process, render, sources,
    store::{MAX_INPUT, Store, read_bounded},
};
use serde_json::json;
use std::io::Write;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use std::time::Duration;

#[derive(Parser)]
#[command(
    version,
    about = "Compute before you send. Local, recoverable evidence for agents."
)]
struct Cli {
    #[arg(long, global = true)]
    cache_dir: Option<PathBuf>,
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Install automatic hooks without changing other integrations.
    Install {
        #[arg(long, value_enum)]
        agent: integration::Agent,
    },
    /// Remove only Scopelet hooks.
    Uninstall {
        #[arg(long, value_enum)]
        agent: integration::Agent,
    },
    /// Persist the automatic compression and response style preference.
    Mode {
        #[arg(value_enum)]
        mode: integration::Preference,
    },
    /// Agent lifecycle adapter; receives one JSON event on stdin.
    Hook {
        #[arg(value_enum)]
        agent: integration::Agent,
    },
    /// Adaptively compress stdin; small or unsuitable inputs remain byte-exact.
    Compress {
        /// Byte target (default 4096, or the profile's).
        #[arg(long)]
        max_bytes: Option<usize>,
        /// The kind of output, as for run --auto.
        #[arg(long, value_enum)]
        profile: Option<scopelet::commands::Profile>,
    },
    /// Compose search, filtering and aggregation. Request schema: skills/scopelet/references/queries.md
    Query {
        #[arg(long)]
        spec: Option<String>,
        /// Quick text search: --repo . --find symbol --context 5
        #[arg(long, conflicts_with = "spec")]
        repo: Option<String>,
        #[arg(long, conflicts_with_all = ["spec", "repo"])]
        file: Option<String>,
        /// How to parse --file (text by default).
        #[arg(long, value_enum, requires = "file", conflicts_with = "spec")]
        format: Option<Format>,
        /// Repository glob to include; repeatable.
        #[arg(long, conflicts_with_all = ["spec", "file"])]
        include: Vec<String>,
        /// Repository glob to exclude; repeatable.
        #[arg(long, conflicts_with_all = ["spec", "file"])]
        exclude: Vec<String>,
        /// Literal text; repeat --find for alternatives.
        #[arg(long, conflicts_with = "spec")]
        find: Vec<String>,
        /// Treat --find patterns as regular expressions.
        #[arg(long, requires = "find", conflicts_with = "spec")]
        regex: bool,
        /// Match --find patterns without regard to case.
        #[arg(long, requires = "find", conflicts_with = "spec")]
        ignore_case: bool,
        // A spec carries its own operations: never accept flags it will ignore.
        /// Lines around each match (default 3).
        #[arg(long, requires = "find", conflicts_with = "spec")]
        context: Option<usize>,
        #[arg(long, conflicts_with = "spec")]
        count: bool,
        #[arg(long, conflicts_with = "spec")]
        filter: Option<String>,
        #[arg(
            long,
            requires = "filter",
            conflicts_with = "spec",
            allow_negative_numbers = true
        )]
        equals: Option<String>,
        #[arg(long, conflicts_with = "spec")]
        project: Vec<String>,
        /// Drop records identical to an earlier one.
        #[arg(long, conflicts_with = "spec")]
        unique: bool,
        /// Group by a JSON pointer; groups come largest first.
        #[arg(long, conflicts_with = "spec")]
        group: Option<String>,
        /// Show only the first N records (the N largest groups); the saved
        /// artifact keeps every record.
        #[arg(long)]
        top: Option<usize>,
        #[arg(long, value_enum, default_value = "json")]
        output: Output,
        #[arg(long, value_enum)]
        mode: Option<Mode>,
        #[arg(long)]
        max_bytes: Option<usize>,
    },
    /// Run once, preserve original stdout/stderr, and return bounded excerpts.
    Run {
        /// Adaptive stream output for automatic hooks; preserve small outputs
        /// verbatim. All of stdout is written, then all of stderr: the order
        /// in which the command alternated them is not known. Add 2>&1 to the
        /// command when it matters.
        #[arg(long, conflicts_with_all = ["focus", "format", "mode", "output"])]
        auto: bool,
        #[arg(long, value_enum, default_value = "json")]
        output: Output,
        #[arg(long, value_enum, default_value = "default")]
        mode: Mode,
        #[arg(long)]
        max_bytes: Option<usize>,
        /// With --auto: the kind of output, which sets the compact budget
        /// (unless --max-bytes is given) and, for file-read, reads the output
        /// as a file rather than as an outcome.
        #[arg(long, value_enum, requires = "auto")]
        profile: Option<scopelet::commands::Profile>,
        /// With --auto: the hook context this run belongs to (16 or more hex
        /// characters of its key), whose prompt anchors shape the view.
        #[arg(long, requires = "auto")]
        session: Option<String>,
        #[arg(long, default_value_t = 120)]
        timeout: u64,
        #[arg(long, value_enum, default_value = "text")]
        format: Format,
        #[arg(long)]
        focus: Option<String>,
        #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
        command: Vec<String>,
    },
    /// Recover an immutable snapshot or page a saved result.
    Expand {
        /// artifact:<sha256> or blob:<sha256>, a bare hash, a unique prefix of
        /// at least 8 hex characters, or last (the latest automatic view of
        /// this session when the host names it, else of the cache; a note
        /// says which).
        id: String,
        /// Search literal text in immutable originals; repeat for alternatives.
        #[arg(long, conflicts_with_all = ["raw", "manifest", "start", "end"])]
        find: Vec<String>,
        /// Treat --find patterns as regular expressions.
        #[arg(long, requires = "find")]
        regex: bool,
        /// Match --find patterns without regard to case.
        #[arg(long, requires = "find")]
        ignore_case: bool,
        #[arg(long, default_value_t = 3, requires = "find")]
        context: usize,
        /// Restrict an artifact search to an exact source label from its manifest.
        #[arg(long, requires = "find")]
        source: Option<String>,
        #[arg(long, conflicts_with_all = ["manifest", "start", "end", "find", "source"])]
        raw: bool,
        #[arg(long)]
        manifest: bool,
        /// Record position to page an artifact or a search result from.
        #[arg(long, default_value_t = 0, conflicts_with_all = ["start", "end"])]
        offset: usize,
        #[arg(long)]
        start: Option<usize>,
        #[arg(long)]
        end: Option<usize>,
        #[arg(long, default_value_t = 16384)]
        max_bytes: usize,
    },
    /// Show native capabilities and optional external adapters.
    Doctor,
    /// Deterministic offline correctness and byte-size check (no model calls).
    Bench,
    /// Summarize the local event journal: compressions, bytes saved, why
    /// outputs passed through, and how often a compressed view was expanded.
    Stats {
        #[arg(long, default_value_t = 30)]
        days: u64,
    },
    /// Explicitly remove cached artifacts and originals older than this age.
    Clean {
        #[arg(long, default_value_t = 7)]
        older_days: u64,
        /// Then evict least recently used items until the cache fits, e.g.
        /// 500M or 2G; items modified within the last hour are kept.
        #[arg(long, value_parser = parse_size)]
        max_size: Option<u64>,
    },
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum Output {
    Json,
    Compact,
}

fn main() {
    let cli = Cli::parse();
    // What stores evidence also keeps the store from growing for ever, once
    // its answer is written. A hook does so at a session start only: its host
    // waits for it.
    let cache = matches!(
        cli.command,
        Cmd::Compress { .. } | Cmd::Query { .. } | Cmd::Run { .. } | Cmd::Expand { .. }
    )
    .then(|| cli.cache_dir.clone());
    match execute(cli) {
        Ok(code) => {
            if let Some(cache) = cache {
                // Everything is written: a panic must not write it again.
                std::panic::set_hook(Box::new(move |_| std::process::exit(code)));
                process::interruptible_after(code, || integration::clean_automatically(cache));
            }
            std::process::exit(code)
        }
        Err(error) => {
            say(&json!({"error":format!("{error:#}")}));
            std::process::exit(2);
        }
    }
}

/// A line on stderr. Unlike `eprintln!`, a stderr nobody reads is no panic.
fn say(line: &dyn std::fmt::Display) {
    let _ = process::interruptible(|| writeln!(std::io::stderr(), "{line}"));
}

/// Write one of a command's streams where the command wrote it.
fn emit(bytes: &[u8], stderr: bool) -> std::io::Result<()> {
    process::interruptible(|| {
        if stderr {
            std::io::stderr().write_all(bytes)
        } else {
            let mut stdout = std::io::stdout();
            stdout.write_all(bytes)?;
            stdout.flush()
        }
    })
}

/// `emit` for a command that ran, whose status `code` stands. A reader that
/// left takes nothing with it; output that could not be written (a full disk)
/// is lost, so it is reported and never ends as a success.
fn deliver(bytes: &[u8], stderr: bool, code: &mut i32) {
    if let Err(error) = emit(bytes, stderr)
        && error.kind() != std::io::ErrorKind::BrokenPipe
    {
        say(&json!({"error":format!("write output: {error}")}));
        if *code == 0 {
            *code = 2;
        }
    }
}

/// From here on, a panic writes the streams (their bytes, whether each is
/// stderr) not counted in the returned number yet, as they were captured, then
/// `note`, and exits with `code`: a defect of Scopelet costs its reader the
/// saving, never the output. A hook and not a `catch_unwind`, since a release
/// build aborts on a panic.
fn pass_through_on_panic(
    streams: Vec<(&'static [u8], bool)>,
    note: Option<String>,
    code: i32,
) -> Arc<AtomicUsize> {
    let written = Arc::new(AtomicUsize::new(0));
    let done = written.clone();
    std::panic::set_hook(Box::new(move |_| {
        for (bytes, stderr) in streams.iter().skip(done.load(Ordering::SeqCst)) {
            let _ = emit(bytes, *stderr);
        }
        if let Some(note) = &note {
            say(note);
        }
        std::process::exit(code);
    }));
    written
}

/// What the capture limit left out of each stream, for a note.
fn left_out(result: &process::Captured) -> String {
    [
        ("stdout", &result.stdout, result.stdout_gap),
        ("stderr", &result.stderr, result.stderr_gap),
    ]
    .into_iter()
    .filter_map(|(name, saved, gap)| Some(format!("; {name}: {}", gap?.describe(saved))))
    .collect()
}

/// Both streams for the rest of this process, each with a line where the
/// capture limit left some out: what is saved, shown or passed on never joins
/// two lines that did not follow each other.
fn marked_streams(result: process::Captured) -> (&'static [u8], &'static [u8]) {
    let mark = |saved: Vec<u8>, gap: Option<process::Gap>| -> &'static [u8] {
        match gap {
            Some(gap) => gap.mark(saved).leak(),
            None => saved.leak(),
        }
    };
    (
        mark(result.stdout, result.stdout_gap),
        mark(result.stderr, result.stderr_gap),
    )
}

/// A byte size: digits with an optional K, M or G suffix (binary multiples).
fn parse_size(text: &str) -> Result<u64, String> {
    let (digits, unit) = match text.find(|c: char| !c.is_ascii_digit()) {
        Some(i) => text.split_at(i),
        None => (text, ""),
    };
    let shift = match unit
        .to_ascii_uppercase()
        .trim_end_matches("IB")
        .trim_end_matches('B')
    {
        "" => 0,
        "K" => 10,
        "M" => 20,
        "G" => 30,
        _ => {
            return Err(format!(
                "invalid size {text:?}; use bytes or a K, M or G suffix"
            ));
        }
    };
    digits
        .parse::<u64>()
        .ok()
        .and_then(|n| n.checked_mul(1 << shift))
        .ok_or_else(|| format!("invalid size {text:?}"))
}

fn print(value: &impl serde::Serialize) -> Result<()> {
    process::interruptible(|| {
        let mut lock = std::io::stdout().lock();
        serde_json::to_writer(&mut lock, value)?;
        writeln!(lock)?;
        Ok(())
    })
}

/// Dataset metadata without records, kept inside the same byte budget as a view.
/// A wide scan can hold thousands of snapshots, so the list is paged by budget.
/// `schema` is the stored artifact's: a schema-2 artifact names the blob its
/// records are parsed from, which the manifest says.
fn manifest_view(data: &Dataset, max_bytes: usize, schema: u32) -> Result<serde_json::Value> {
    const NOTE: &str = "Manifest truncated: snapshots listed are the first of total_snapshots. Raise --max-bytes, or expand --raw for the whole artifact.";
    let mut meta = Dataset {
        schema_version: data.schema_version,
        scan_complete: data.scan_complete,
        examined: data.examined,
        skipped: data.skipped.clone(),
        notes: data.notes.clone(),
        snapshots: Vec::new(),
        records: Vec::new(),
    };
    // Reserve the truncation note and the counts appended below.
    let mut size = serde_json::to_vec(&meta)?.len() + NOTE.len() + 128;
    for snapshot in &data.snapshots {
        let entry = serde_json::to_vec(snapshot)?.len() + 1;
        if size + entry > max_bytes {
            break;
        }
        size += entry;
        meta.snapshots.push(snapshot.clone());
    }
    if meta.snapshots.len() < data.snapshots.len() {
        meta.notes.push(NOTE.into());
    }
    let shown = meta.snapshots.len();
    let mut value = serde_json::to_value(&meta)?;
    let object = value.as_object_mut().unwrap();
    object.remove("records");
    object.insert("total_records".into(), json!(data.records.len()));
    object.insert("total_snapshots".into(), json!(data.snapshots.len()));
    object.insert("shown_snapshots".into(), json!(shown));
    if schema != 1 {
        object.insert("artifact_schema_version".into(), json!(schema));
    }
    ensure!(
        serde_json::to_vec(&value)?.len() <= max_bytes,
        "manifest metadata exceeds output budget; increase max_bytes"
    );
    Ok(value)
}

/// The first `top` records of a stored dataset. The artifact keeps them all;
/// the view counts them all, so the rest is omitted, never absent.
fn top_view(
    data: &Dataset,
    store: &Store,
    mode: Mode,
    budget: usize,
    top: usize,
) -> Result<render::View> {
    const NOTE: &str =
        "--top limited this view; the artifact holds every record (page it with expand --offset).";
    let artifact = store.put_json(data)?;
    // Field by field: a clone would copy every record to show a few.
    let shown = Dataset {
        schema_version: data.schema_version,
        scan_complete: data.scan_complete,
        examined: data.examined,
        skipped: data.skipped.clone(),
        notes: data.notes.clone(),
        snapshots: data.snapshots.clone(),
        records: data.records[..top].to_vec(),
    };
    // Leave room for the note and the larger counts patched in below.
    let mut view = render::render_stored(&shown, artifact, mode, budget - NOTE.len() - 64, 0)?;
    view.total_records = data.records.len();
    view.omitted_records = view.total_records - view.shown_records;
    view.next_offset = (view.blocked_record.is_none()).then_some(view.shown_records);
    view.stop_early(NOTE);
    Ok(view)
}

fn execute(cli: Cli) -> Result<i32> {
    match &cli.command {
        Cmd::Install { agent } => {
            print(&integration::install(*agent, false)?)?;
            return Ok(0);
        }
        Cmd::Uninstall { agent } => {
            print(&integration::install(*agent, true)?)?;
            return Ok(0);
        }
        Cmd::Mode { mode } => {
            integration::set_mode(*mode)?;
            print(&json!({"mode":mode}))?;
            return Ok(0);
        }
        Cmd::Hook { agent } => {
            // A hook never blocks or breaks its host: an error, a panic (a
            // release build aborts on one) or an unwritable stdout all answer
            // `{}` with status 0, and the host keeps its native output.
            std::panic::set_hook(Box::new(|_| {
                let _ = writeln!(std::io::stdout(), "{{}}");
                std::process::exit(0);
            }));
            let result = integration::hook_stdin(*agent, cli.cache_dir.clone())
                .unwrap_or_else(|_| json!({}));
            let _ = print(&result);
            return Ok(0);
        }
        _ => {}
    }
    let cancel = Arc::new(AtomicBool::new(false));
    scopelet::process::cancel_on_termination(cancel.clone())?;
    if matches!(cli.command, Cmd::Doctor) {
        let mut status = scopelet::adapters::doctor(cancel);
        status["integration"] = integration::doctor();
        print(&status)?;
        return Ok(0);
    }
    if matches!(cli.command, Cmd::Bench) {
        print(&scopelet::benchmark::offline()?)?;
        return Ok(0);
    }
    if let Cmd::Run {
        auto: true,
        command,
        timeout,
        max_bytes,
        profile,
        session,
        ..
    } = &cli.command
    {
        ensure!(
            session
                .as_ref()
                .is_none_or(|key| key.len() >= scopelet::session::PREFIX
                    && key.len() <= 64
                    && key.bytes().all(|b| b.is_ascii_hexdigit())),
            "--session must be 16 to 64 hex characters"
        );
        ensure!(
            max_bytes.is_none_or(|b| (1024..=1024 * 1024).contains(&b)),
            "max_bytes must be 1024..1048576"
        );
        ensure!(
            *timeout > 0 && *timeout <= 3600,
            "timeout must be 1..3600 seconds"
        );
        let result = match process::capture(
            Command::new(&command[0]).args(&command[1..]),
            Duration::from_secs(*timeout),
            MAX_INPUT,
            cancel.clone(),
        ) {
            Ok(result) => result,
            Err(error) => {
                // This run stands in for the native command: a program that
                // cannot start answers as a shell does, on stderr, with 127
                // (not found) or 126 (not executable), not a JSON error.
                let cause = error.root_cause().downcast_ref::<std::io::Error>();
                let reason = match cause.map(std::io::Error::kind) {
                    Some(std::io::ErrorKind::NotFound) => (127, "command not found"),
                    Some(std::io::ErrorKind::PermissionDenied) => (126, "permission denied"),
                    #[cfg(unix)]
                    _ if cause.and_then(std::io::Error::raw_os_error) == Some(libc::ENOEXEC) => {
                        (126, "cannot execute binary file")
                    }
                    _ => return Err(error),
                };
                say(&format!("scopelet: {}: {}", command[0], reason.1));
                return Ok(reason.0);
            }
        };
        let mut code = process::exit_code(&result);
        let incomplete =
            result.capped || result.drain_incomplete || result.timed_out || result.interrupted;
        let gaps = left_out(&result);
        let note = incomplete.then(|| {
            format!(
                "[scopelet capture_complete=false exit_code={code}; saved output may be partial{gaps}]"
            )
        });
        let (stdout, stderr) = marked_streams(result);
        let streams = [(stdout, false), (stderr, true)];
        let written = pass_through_on_panic(streams.to_vec(), note.clone(), code);
        if let Some(key) = session {
            scopelet::session::enter(key);
        }
        // The hook context's prompt anchors, then the terms the command names.
        let mut anchors: Vec<String> = session
            .as_deref()
            .and_then(scopelet::session::find)
            .map(|key| scopelet::session::load(&key).anchors)
            .unwrap_or_default();
        anchors.retain(|t| !scopelet::session::incidental(t));
        anchors.extend(scopelet::commands::argv_anchors(command));
        let program = scopelet::commands::argv_program(command);
        for (bytes, stderr) in streams {
            let output = compress::automatic_journaled(
                "run",
                program.as_deref(),
                bytes,
                cli.cache_dir.clone(),
                *profile,
                *max_bytes,
                &anchors,
            );
            written.fetch_add(1, Ordering::SeqCst);
            deliver(&output, stderr, &mut code);
        }
        if let Some(note) = note {
            say(&note);
        }
        return Ok(code);
    }
    if let Cmd::Stats { days } = cli.command {
        print(&scopelet::events::stats(cli.cache_dir, days))?;
        return Ok(0);
    }
    if let Cmd::Compress { max_bytes, profile } = cli.command {
        ensure!(
            max_bytes.is_none_or(|b| (1024..=1024 * 1024).contains(&b)),
            "max_bytes must be 1024..1048576"
        );
        let mut input = process::Input::open(&cancel)?;
        let (bytes, read) = input.read_past(MAX_INPUT);
        let cancelled = || cancel.load(Ordering::SeqCst);
        let emit = |bytes: &[u8]| {
            if cancelled() {
                process::end_soon();
            }
            emit(bytes, false)
        };
        let bytes: &'static [u8] = bytes.leak();
        let work = || -> Result<()> {
            if read.is_err() || bytes.len() > MAX_INPUT || cancelled() {
                // Cut short, or too large to compress: passed on as it comes.
                emit(bytes)?;
                read?;
                while !cancelled() {
                    // As each read returns: the reader may be following it.
                    let chunk = input.read_some()?;
                    if chunk.is_empty() {
                        break;
                    }
                    emit(chunk)?;
                }
                return Ok(());
            }
            pass_through_on_panic(vec![(bytes, false)], None, 0);
            let output =
                compress::automatic_recorded("cli", bytes, cli.cache_dir, profile, max_bytes);
            emit(&output)?;
            Ok(())
        };
        let worked = work();
        // An interruption is the status, whether or not a reader is left.
        if cancelled() {
            return Ok(130);
        }
        return worked.map(|()| 0);
    }
    let store = Store::open(cli.cache_dir)?;
    match cli.command {
        Cmd::Query {
            spec,
            repo,
            file,
            format,
            include,
            exclude,
            find,
            regex,
            ignore_case,
            context,
            count,
            filter,
            equals,
            project,
            unique,
            group,
            top,
            output,
            mode,
            max_bytes,
        } => {
            let compact = matches!(output, Output::Compact);
            ensure!(
                !(compact && mode.is_some()),
                "--mode applies to JSON output; compact output has its own selection"
            );
            ensure!(!(compact && top.is_some()), "--top applies to JSON output");
            ensure!(top.is_none_or(|n| n > 0), "--top must be at least 1");
            // clap does not enforce `requires` next to a conflicting --repo.
            ensure!(
                format.is_none() || file.is_some(),
                "--format applies to --file; a repository is searched as text"
            );
            let mut request = if let Some(spec) = spec {
                let bytes = if spec == "-" {
                    let (bytes, read) = process::Input::open(&cancel)?.read_past(1024 * 1024);
                    if cancel.load(Ordering::SeqCst) {
                        return Ok(130);
                    }
                    read?;
                    ensure!(bytes.len() <= 1024 * 1024, "request over 1 MiB");
                    bytes
                } else {
                    read_bounded(std::path::Path::new(&spec), 1024 * 1024)?
                };
                serde_json::from_slice::<Request>(&bytes).context("invalid request JSON")?
            } else {
                let source = if let Some(path) = file {
                    Source::File {
                        path,
                        format: format.unwrap_or_default(),
                    }
                } else {
                    Source::Repo {
                        path: repo.unwrap_or_else(|| ".".into()),
                        include,
                        exclude,
                    }
                };
                let mut operations = Vec::new();
                if !find.is_empty() {
                    operations.push(Operation::Search {
                        patterns: find,
                        all: false,
                        regex,
                        ignore_case,
                        context: context.unwrap_or(3),
                    });
                }
                if let Some(pointer) = filter {
                    let equals = equals.context("--filter requires --equals with a JSON value")?;
                    operations.push(Operation::Filter {
                        pointer,
                        equals: serde_json::from_str(&equals)
                            .context("--equals must be JSON; quote string values")?,
                    });
                }
                if !project.is_empty() {
                    operations.push(Operation::Project { pointers: project });
                }
                if unique {
                    operations.push(Operation::Unique {});
                }
                if let Some(pointer) = group {
                    // A shortcut answers "which are most common": largest first.
                    operations.push(Operation::Group {
                        pointer,
                        order: GroupOrder::Count,
                    });
                }
                if count {
                    operations.push(Operation::Count {});
                }
                Request {
                    version: 1,
                    source,
                    operations,
                    mode: Mode::Default,
                    max_bytes: None,
                }
            };
            if let Some(mode) = mode {
                request.mode = mode;
            }
            if max_bytes.is_some() {
                request.max_bytes = max_bytes;
            }
            pipeline::validate(&request)?;
            let data = scopelet::query::execute(&request, &store, cancel.clone())?;
            if matches!(output, Output::Compact) {
                let text = compress::compact(
                    &data,
                    &store,
                    request.max_bytes.unwrap_or(compress::DEFAULT_BUDGET),
                )?;
                emit(text.as_bytes(), false)?;
                return Ok(if cancel.load(std::sync::atomic::Ordering::SeqCst) {
                    130
                } else {
                    0
                });
            }
            let budget = request.max_bytes.unwrap_or(request.mode.budget());
            match top {
                Some(top) if top < data.records.len() => {
                    print(&top_view(&data, &store, request.mode, budget, top)?)?
                }
                _ => print(&render::render(&data, &store, request.mode, budget, 0)?)?,
            }
        }
        Cmd::Run {
            auto: _,
            profile: _,
            session: _,
            output,
            mode,
            max_bytes,
            timeout,
            format,
            focus,
            command,
        } => {
            ensure!(
                timeout > 0 && timeout <= 3600,
                "timeout must be 1..3600 seconds"
            );
            let budget = max_bytes.unwrap_or(mode.budget());
            ensure!(
                (1024..=1024 * 1024).contains(&budget),
                "max_bytes must be 1024..1048576"
            );
            ensure!(
                focus.as_ref().is_none_or(|q| !q.trim().is_empty()),
                "focus must not be empty"
            );
            let result = process::capture(
                Command::new(&command[0]).args(&command[1..]),
                Duration::from_secs(timeout),
                MAX_INPUT,
                cancel.clone(),
            )?;
            let mut code = process::exit_code(&result);
            let whole = !(result.capped
                || result.drain_incomplete
                || result.timed_out
                || result.interrupted);
            let gaps = left_out(&result);
            let (stdout, stderr) = marked_streams(result);
            let streams = [(stdout, false), (stderr, true)];
            pass_through_on_panic(streams.to_vec(), None, code);
            // The command ran: whatever fails from here on shows what it
            // printed, says why, and keeps its status.
            let report = || -> Result<()> {
                let mut data = Dataset::default();
                data.notes.push(format!("command exit_code={code}; stdin closed; stdout and stderr captured independently, interleaving is not reconstructed"));
                if !whole {
                    data.incomplete(format!("command interrupted, timed out or output exceeded 32 MiB per stream; saved bytes are partial{gaps}"));
                }
                // Preserve both streams even if parsing one fails.
                let stdout_blob = store.put("blob", stdout)?;
                let stderr_blob = store.put("blob", stderr)?;
                let mut ingest = |name, blob: &String, bytes: &[u8], format| {
                    let (blob, bytes) = (blob.clone(), bytes.to_vec());
                    sources::ingest_stored(&mut data, name, blob, bytes, None, format)
                };
                let parsed = ingest("stdout", &stdout_blob, stdout, format)
                    .and_then(|()| ingest("stderr", &stderr_blob, stderr, Format::Text));
                if let Err(error) = parsed {
                    print(
                        &json!({"exit_code":code,"capture_complete":whole,"parse_error":format!("{error:#}"),"stdout":stdout_blob,"stderr":stderr_blob}),
                    )?;
                    return Ok(());
                }
                let mut chunks = Vec::new();
                for mut record in std::mem::take(&mut data.records) {
                    if record.value.is_some() {
                        chunks.push(record);
                        continue;
                    }
                    let text = std::mem::take(&mut record.text);
                    // Adapt block size so newline-heavy captures cannot create millions of records.
                    let block_lines = text.split_inclusive('\n').count().div_ceil(10_000).max(20);
                    let mut lines = text.split_inclusive('\n').peekable();
                    let mut start = 1;
                    while lines.peek().is_some() {
                        let mut text = String::new();
                        let mut count = 0;
                        for line in lines.by_ref().take(block_lines) {
                            text.push_str(line);
                            count += 1;
                        }
                        chunks.push(Record {
                            text,
                            start_line: Some(start),
                            end_line: Some(start + count - 1),
                            ..record.clone()
                        });
                        start += count;
                    }
                }
                data.records = chunks;
                if let Some(query) = focus {
                    pipeline::apply(&mut data, &[Operation::Rank { query }])?;
                } else if code != 0 {
                    // Failed command: last stderr/stdout blocks first. Everything stays recoverable.
                    data.records.reverse();
                    // JSON records carry no line numbers, so do not promise them here.
                    data.notes.push("Failed command: blocks displayed from the end of stderr, then stdout; each record keeps its source label, and line numbers where it has them.".into());
                }
                data.examined = 2;
                if matches!(output, Output::Compact) {
                    let prefix =
                        format!("exit_code={code} stdout={stdout_blob} stderr={stderr_blob}\n");
                    ensure!(budget >= prefix.len() + 512, "compact run budget too small");
                    let text = compress::compact(&data, &store, budget - prefix.len())?;
                    emit(format!("{prefix}{text}").as_bytes(), false)?;
                    return Ok(());
                }
                let envelope_bytes = serde_json::to_vec(
                &json!({"exit_code":code,"stdout":stdout_blob,"stderr":stderr_blob,"result":null}),
            )?
            .len();
                let view = render::render(&data, &store, mode, budget - envelope_bytes, 0)?;
                print(
                    &json!({"exit_code":code,"stdout":stdout_blob,"stderr":stderr_blob,"result":view}),
                )?;
                Ok(())
            };
            if let Err(error) = report() {
                for (bytes, stderr) in streams {
                    deliver(bytes, stderr, &mut code);
                }
                say(&json!({"error":format!("{error:#}")}));
            }
            return Ok(code);
        }
        Cmd::Expand {
            id,
            find,
            regex,
            ignore_case,
            context,
            source,
            raw,
            manifest,
            offset,
            start,
            end,
            max_bytes,
        } => {
            ensure!(
                (1024..=1024 * 1024).contains(&max_bytes),
                "max_bytes must be 1024..1048576"
            );
            // Parallel sessions share a cache: an answer about `last` says
            // which run it read, inside the byte budget of the view.
            let note = match id.trim() {
                "last" => Some(store.last()?),
                _ => None,
            };
            let id = match &note {
                Some(last) => last.run.artifact.clone(),
                None => store.resolve(&id)?,
            };
            let note = note.map(|last| last.note());
            ensure!(
                offset == 0 || !find.is_empty() || !(raw || manifest || id.starts_with("blob:")),
                "--offset pages the records of an artifact or of a search; page a blob by lines with --start and --end"
            );
            let max_bytes = match &note {
                Some(note) => max_bytes - serde_json::to_vec(note)?.len() - 16,
                None => max_bytes,
            };
            let show = |mut view: render::View| {
                if let Some(note) = &note {
                    view.notes.insert(0, note.clone());
                }
                print(&view)
            };
            let how = if !find.is_empty() {
                "find"
            } else if raw {
                "raw"
            } else if manifest {
                "manifest"
            } else if id.starts_with("blob:") {
                "range"
            } else {
                "page"
            };
            let expand = || -> Result<()> {
                if !find.is_empty() {
                    let data = scopelet::recovery::search(
                        &store,
                        &id,
                        &find,
                        (regex, ignore_case),
                        context,
                        source.as_deref(),
                    )?;
                    return show(scopelet::recovery::render(
                        &data, &store, max_bytes, offset,
                    )?);
                }
                if id.starts_with("blob:") && !raw {
                    ensure!(!manifest, "--manifest requires an artifact");
                    // A blob is paged by lines: the lines that fit, then next_start.
                    return print(&scopelet::recovery::page(
                        &store,
                        &id,
                        start.unwrap_or(1),
                        end.unwrap_or(usize::MAX),
                        max_bytes,
                    )?);
                }
                let bytes = store.get(&id)?;
                // Expansion is use: keep the item out of the next age-based cleanup.
                store.touch(&id);
                if raw {
                    if let Some(note) = &note {
                        say(note);
                    }
                    emit(&bytes, false)?;
                    return Ok(());
                }
                if id.starts_with("artifact:") {
                    let read = store.dataset_from(&bytes);
                    if manifest {
                        let schema = scopelet::store::artifact_schema(&bytes)?;
                        // Without its original, an artifact still names it.
                        let (data, lost) = match read {
                            Ok(data) => (data, false),
                            Err(error) => {
                                let mut head = store.dataset_head(&id)?;
                                head.notes
                                    .push(format!("The records cannot be read: {error:#}"));
                                (head, true)
                            }
                        };
                        let mut value = manifest_view(&data, max_bytes, schema)?;
                        if lost {
                            value["total_records"] = json!(null);
                        }
                        if let (Some(note), Some(notes)) = (&note, value["notes"].as_array_mut()) {
                            notes.insert(0, json!(note));
                        }
                        print(&value)?;
                    } else {
                        let data = read?;
                        ensure!(
                            start.is_none() && end.is_none(),
                            "line ranges require a blob reference"
                        );
                        // The dataset is already stored under this id; do not write it again.
                        show(render::render_stored(
                            &data,
                            id.clone(),
                            Mode::Default,
                            max_bytes,
                            offset,
                        )?)?;
                    }
                }
                Ok(())
            };
            expand()?;
            // Journaled once the evidence was read: a failed expansion read
            // nothing and must not count toward a profile's expand rate.
            scopelet::events::expanded(Some(store.root.clone()), &id, how);
            // A raw original is bytes for a file or a pipe, complete or not.
            if raw && find.is_empty() {
                return Ok(0);
            }
        }
        Cmd::Clean {
            older_days,
            max_size,
        } => {
            let report = store.clean_with(older_days, max_size)?;
            // Session markers only gate hook context: a failure to purge them
            // does not fail the cleanup, but the count is then unknown (null).
            let sessions = integration::clean_sessions(older_days).ok();
            let mut value = serde_json::to_value(report)?;
            value["sessions_removed"] = json!(sessions);
            value["cache"] = json!(store.root);
            print(&value)?
        }
        Cmd::Doctor
        | Cmd::Bench
        | Cmd::Install { .. }
        | Cmd::Uninstall { .. }
        | Cmd::Mode { .. }
        | Cmd::Hook { .. }
        | Cmd::Stats { .. }
        | Cmd::Compress { .. } => unreachable!(),
    }
    Ok(if cancel.load(std::sync::atomic::Ordering::SeqCst) {
        130
    } else {
        0
    })
}
