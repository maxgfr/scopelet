//! Private per-context hook state, one file per conversation context under
//! `<config>/sessions/`: the response mode last announced, the outputs already
//! shown in that context and the relevance anchors of its prompts. A
//! subagent is a context of its own. Nothing here reaches the event journal.
use crate::{
    integration::Preference,
    store::{content_hash_name, digest},
};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::PathBuf,
    sync::{LazyLock, Mutex},
};

/// Outputs remembered per context; the oldest are forgotten first.
pub const MAX_SEEN: usize = 512;
/// Hex characters kept of an output's hash, and of a context key passed on a
/// command line (`run --session`).
pub const PREFIX: usize = 16;
/// Prompt terms remembered per context; the newest replace the oldest.
pub const MAX_ANCHORS: usize = 32;
/// Failure signatures counted per turn; the oldest are forgotten first.
pub const MAX_FAILURES: usize = 32;
/// Byte length of a term worth matching: shorter ones match everywhere.
pub const ANCHOR_BYTES: std::ops::RangeInclusive<usize> = 3..=64;

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
pub struct State {
    /// The mode whose guidance this context last received.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<Preference>,
    /// Hash prefixes of outputs already shown, oldest first.
    #[serde(default)]
    pub seen: Vec<String>,
    /// Terms of recent prompts, oldest first.
    #[serde(default)]
    pub anchors: Vec<String>,
    /// Failure signatures seen in this turn (since the last prompt) and how
    /// often each recurred, oldest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failures: Vec<(String, u8)>,
    /// Whether this turn already received a loop note.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub nudged: bool,
}

impl State {
    /// Whether output with this hash prefix was already shown here.
    pub fn saw(&self, hash: &str) -> bool {
        self.seen.iter().any(|h| h == hash)
    }
    /// Remember output with this hash prefix as shown, forgetting the oldest
    /// beyond `MAX_SEEN`.
    pub fn remember(&mut self, hash: &str) {
        self.seen.retain(|h| h != hash);
        self.seen.push(hash.to_owned());
        let excess = self.seen.len().saturating_sub(MAX_SEEN);
        self.seen.drain(..excess);
    }
    /// Count one more occurrence of a failure signature in this turn and
    /// return how many there were, forgetting the oldest signature beyond
    /// `MAX_FAILURES`.
    pub fn failed(&mut self, signature: &str) -> u8 {
        let count = match self.failures.iter_mut().find(|(s, _)| s == signature) {
            Some((_, n)) => {
                *n = n.saturating_add(1);
                *n
            }
            None => {
                self.failures.push((signature.to_owned(), 1));
                1
            }
        };
        let excess = self.failures.len().saturating_sub(MAX_FAILURES);
        self.failures.drain(..excess);
        count
    }
    /// A new prompt starts a new turn: its failures are counted afresh.
    pub fn new_turn(&mut self) {
        self.failures.clear();
        self.nudged = false;
    }
    /// Add a prompt's terms, newest last, forgetting the oldest beyond
    /// `MAX_ANCHORS`.
    pub fn anchor(&mut self, terms: Vec<String>) {
        for term in terms {
            self.anchors.retain(|t| *t != term);
            self.anchors.push(term);
        }
        let excess = self.anchors.len().saturating_sub(MAX_ANCHORS);
        self.anchors.drain(..excess);
    }
}

/// Occurrences of one failure in a turn before the agent is told.
pub const LOOP_REPEATS: u8 = 3;

/// What a hook changes in a context's state. A value rather than code: a hook
/// that cannot get at the state leaves it for the one that has it.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Change {
    /// Hash prefixes of outputs the context was shown.
    Shown(Vec<String>),
    /// The signature of a failure it was reported.
    Failed(String),
    /// A session start: what follows a compaction or a clear no longer holds
    /// what came before, nor, after a clear, the task.
    Started {
        mode: Preference,
        forget_shown: bool,
        forget_task: bool,
    },
    /// A prompt, which opens a new turn, and its terms.
    Prompted {
        mode: Preference,
        anchors: Vec<String>,
    },
}

/// What a hook needs to know of the change it made.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    /// The mode is to be announced: a start, or another mode than last time.
    pub announce: bool,
    /// How often the failure was reported in this turn.
    pub failures: u8,
    /// This occurrence of it is the one to tell the agent about.
    pub note: bool,
}

impl Change {
    fn apply(&self, state: &mut State) -> Outcome {
        let mut outcome = Outcome::default();
        match self {
            Self::Shown(hashes) => hashes.iter().for_each(|hash| state.remember(hash)),
            Self::Failed(signature) => {
                outcome.failures = state.failed(signature);
                outcome.note = outcome.failures >= LOOP_REPEATS && !state.nudged;
                state.nudged |= outcome.note;
            }
            Self::Started {
                mode,
                forget_shown,
                forget_task,
            } => {
                if *forget_shown {
                    state.seen.clear();
                }
                if *forget_task {
                    state.anchors.clear();
                }
                state.new_turn();
                state.mode = Some(*mode);
                outcome.announce = true;
            }
            Self::Prompted { mode, anchors } => {
                state.new_turn();
                state.anchor(anchors.clone());
                outcome.announce = state.mode != Some(*mode);
                state.mode = Some(*mode);
            }
        }
        outcome
    }
}

/// Quoted text, paths, identifiers and error codes. Numbers are matched so
/// that their digits never start an identifier, then dropped.
static TERM: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(concat!(
        r#""([^"\n]+)"|`([^`\n]+)`"#,
        r#"|(?:^|[\s(\[{:,])'([^'\s](?:[^'\n]*[^'\s])?)'(?:$|[\s)\]}.,:;!?])"#,
        r"|((?:\.{0,2}/)?[\w.-]+(?:/[\w.-]+)+/?|[\w-]{2,}\.[A-Za-z][A-Za-z0-9]{0,4}\b)",
        r"|([A-Za-z_][A-Za-z0-9_]*)",
        r"|(\b[0-9]{3,}\b)",
    ))
    .unwrap()
});

/// Whether a bare word names something specific: snake_case, CamelCase or
/// mixedCase, or an error code (`E0502`, `TS2345`). A capitalized or upper
/// case word alone is ordinary prose.
fn specific(word: &str) -> bool {
    let has = |f: fn(&char) -> bool| word.chars().any(|c| f(&c));
    let upper = word.chars().filter(char::is_ascii_uppercase).count();
    let first_lower = word.starts_with(|c: char| c.is_ascii_lowercase());
    let code = word.starts_with(|c: char| c.is_ascii_uppercase())
        && word.ends_with(|c: char| c.is_ascii_digit())
        && word
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit());
    (word.contains('_') && has(char::is_ascii_alphanumeric))
        || (has(char::is_ascii_lowercase) && (upper >= 2 || (first_lower && upper >= 1)))
        || code
}

/// The terms of a prompt an output line is likely to contain, in the order each
/// was last written: quoted text, paths and file names, identifiers in
/// snake_case or CamelCase and error codes. Deterministic and literal; 3 to
/// 64 bytes each, the last `MAX_ANCHORS` of them: what is asked often follows
/// what was pasted. A bare number (a line, a count, a
/// year) and a tool call id (`toolu_...`) match lines by accident, and a
/// prompt the host generates (`<task-notification>`) names no task: none of
/// them is a term.
pub fn prompt_anchors(prompt: &str) -> Vec<String> {
    let mut terms: Vec<String> = Vec::new();
    if prompt.trim_start().starts_with("<task-notification>") {
        return terms;
    }
    for found in TERM.captures_iter(prompt) {
        let term = if let Some(m) = found.get(4) {
            m.as_str().trim_end_matches(['.', ',', '/'])
        } else if let Some(m) = found.get(5) {
            if !specific(m.as_str()) {
                continue;
            }
            m.as_str()
        } else {
            match (1..=6).find_map(|i| found.get(i)) {
                Some(m) => m.as_str().trim(),
                None => continue,
            }
        };
        if incidental(term) || !ANCHOR_BYTES.contains(&term.len()) {
            continue;
        }
        if let Some(at) = terms.iter().position(|t| t == term) {
            terms.remove(at);
        } else if terms.len() == MAX_ANCHORS {
            terms.remove(0);
        }
        terms.push(term.to_owned());
    }
    terms
}

/// A bare number or a tool call id: no term, even one stored by an earlier
/// version.
pub fn incidental(term: &str) -> bool {
    term.bytes().all(|b| b.is_ascii_digit()) || term.starts_with("toolu_")
}

/// The file name of a context: the session, and the subagent inside it when
/// there is one. The main context keeps the name earlier versions used.
pub fn key(session: &str, agent: Option<&str>) -> String {
    match agent.filter(|a| !a.is_empty()) {
        Some(agent) => digest(format!("{session}\n{agent}").as_bytes()),
        None => digest(session.as_bytes()),
    }
}

/// The hash prefix by which a context or an output is remembered.
pub fn short(hash: &str) -> &str {
    &hash[..PREFIX.min(hash.len())]
}

/// Conversations a hook or a wrapped run was told it works for.
static ENTERED: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// This process works for the context `key` (or a prefix of it, at least
/// `PREFIX` characters): `current` names it from now on.
pub fn enter(key: &str) {
    if let Ok(mut entered) = ENTERED.lock() {
        entered.push(short(key).to_ascii_lowercase());
    }
}

/// Short keys of the conversations this process belongs to: those it was told
/// of, and the ones whose id the host puts in the environment of the commands
/// it runs (Claude Code's session, Codex's thread and root session), which is
/// how a recovery typed by the agent is known to be of the same conversation
/// as the hook that wrote the view.
pub fn current() -> Vec<String> {
    let mut keys = ENTERED.lock().map(|k| k.clone()).unwrap_or_default();
    for name in [
        "CLAUDE_CODE_SESSION_ID",
        "CODEX_THREAD_ID",
        "CODEX_SESSION_ID",
    ] {
        if let Ok(session) = std::env::var(name)
            && !session.is_empty()
        {
            keys.push(short(&key(&session, None)).to_owned());
        }
    }
    keys.sort();
    keys.dedup();
    keys
}

fn folder() -> Result<PathBuf> {
    Ok(crate::integration::root()?.join("sessions"))
}

/// The state of a context, with the changes left for it that are not in its
/// file yet; a missing or unreadable file is a fresh context.
pub fn load(key: &str) -> State {
    // Read before the file: a change that moves there meanwhile is seen twice,
    // which changes nothing, and never missed.
    let left = pending(Some(key));
    let mut state = stored(key);
    for (_, change) in left {
        change.apply(&mut state);
    }
    state
}

/// The state in a context's file. Earlier versions stored the bare mode, which
/// is read as such.
fn stored(key: &str) -> State {
    let Ok(bytes) = folder().and_then(|f| Ok(fs::read(f.join(key))?)) else {
        return State::default();
    };
    serde_json::from_slice(&bytes)
        .or_else(|_| {
            serde_json::from_slice::<Preference>(&bytes).map(|mode| State {
                mode: Some(mode),
                ..State::default()
            })
        })
        .unwrap_or_default()
}

/// Whether a file of the sessions directory is a state some version wrote: the
/// name of a context, and a bare mode or an object with the two lists every
/// state has.
pub(crate) fn is_state(name: &str, bytes: &[u8]) -> bool {
    content_hash_name(name)
        && (serde_json::from_slice::<Preference>(bytes).is_ok()
            || serde_json::from_slice::<serde_json::Value>(bytes)
                .is_ok_and(|value| value["seen"].is_array() && value["anchors"].is_array())
                && serde_json::from_slice::<State>(bytes).is_ok())
}

/// Whether a file of the pending directory is a change some hook left.
pub(crate) fn is_change(name: &str, bytes: &[u8]) -> bool {
    context_of(std::path::Path::new(name)).is_some()
        && serde_json::from_slice::<Change>(bytes).is_ok()
}

fn save(key: &str, state: &State) -> Result<()> {
    crate::integration::write_atomic(&folder()?.join(key), &serde_json::to_vec(state)?)
}

/// Where changes wait for the hook that has the lock, one file each, named
/// `KEY-TIME-PID` so that they sort by context, then in the order they came.
/// Nothing else is written there.
pub(crate) const PENDING: &str = "pending";

/// The changes left for one context, or for all of them, in order. One that
/// cannot be read (a later version's) stays where it is.
fn pending(key: Option<&str>) -> Vec<(PathBuf, Change)> {
    let Ok(entries) = folder().and_then(|f| Ok(fs::read_dir(f.join(PENDING))?)) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    paths.retain(|path| context_of(path).is_some_and(|k| key.is_none_or(|key| k == key)));
    paths.sort();
    paths
        .into_iter()
        .filter_map(|path| {
            let change = serde_json::from_slice(&fs::read(&path).ok()?).ok()?;
            Some((path, change))
        })
        .collect()
}

/// The context a waiting change is for, by its file's name, which is exactly
/// the one `leave` gives.
fn context_of(path: &std::path::Path) -> Option<&str> {
    let mut parts = path.file_name()?.to_str()?.split('-');
    let (key, time, pid) = (parts.next()?, parts.next()?, parts.next()?);
    let digits = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    let ours = content_hash_name(key) && time.len() == 20 && digits(time) && digits(pid);
    (ours && parts.next().is_none()).then_some(key)
}

/// Leave a change for the hook that has the lock.
fn leave(key: &str, change: &Change) -> Result<()> {
    let time = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_nanos());
    let name = format!("{key}-{time:020}-{}", std::process::id());
    crate::integration::write_atomic(
        &folder()?.join(PENDING).join(name),
        &serde_json::to_vec(change)?,
    )
}

/// How long a hook waits for another one's update when it needs the state to
/// answer. A hook never blocks on another.
const LOCK_WAIT: std::time::Duration = std::time::Duration::from_millis(100);
/// Rounds in which one hook takes in what others left while it worked: each
/// takes all there is, so more than a few mean that others are at it too.
const SETTLE_ROUNDS: usize = 64;

/// The advisory lock on the sessions directory, released when it is dropped or
/// when its process dies, however it dies.
enum Lock {
    Held(Option<fs::File>),
    /// Another hook has it.
    Busy,
}

/// The lock, waited for up to `wait`. A platform or a filesystem without such
/// locks answers as if it were free.
#[cfg(unix)]
fn lock(wait: std::time::Duration) -> Result<Lock> {
    use std::os::fd::AsRawFd;
    let directory = fs::File::open(folder()?).context("open the sessions directory")?;
    let started = std::time::Instant::now();
    loop {
        // SAFETY: flock on a valid open descriptor has no memory effects.
        if unsafe { libc::flock(directory.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(Lock::Held(Some(directory)));
        }
        if std::io::Error::last_os_error().kind() != std::io::ErrorKind::WouldBlock {
            return Ok(Lock::Held(None));
        }
        if started.elapsed() >= wait {
            return Ok(Lock::Busy);
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
}
#[cfg(not(unix))]
fn lock(_: std::time::Duration) -> Result<Lock> {
    Ok(Lock::Held(None))
}

/// Change a context's state as one step, and say what came of it. The hooks
/// of one context run side by side (parallel tool calls, a subagent next to its
/// session), and none may erase what another just remembered.
///
/// The state's file is only written by the hook that has the lock. One that
/// does not get it leaves its change in a file of its own, then looks at the
/// lock once more: whoever has it then looks for such files after releasing it,
/// so each change is taken in by its author or by a hook still at work, however
/// long one is held up. Until then, and if that hook dies, `load` reads it
/// where it is.
pub fn update(key: &str, change: &Change) -> Result<Outcome> {
    crate::integration::private_dir(&folder()?.join(PENDING))?;
    // A hook that only remembers has nothing to wait for.
    let wait = match change {
        Change::Shown(_) => std::time::Duration::ZERO,
        _ => LOCK_WAIT,
    };
    let outcome = match lock(wait)? {
        Lock::Held(_held) => settle(Some((key, change)))?,
        Lock::Busy => {
            let outcome = change.apply(&mut load(key));
            leave(key, change)?;
            Some(outcome)
        }
    };
    // Changes others left while the lock was held here, or this one's own.
    for _ in 0..SETTLE_ROUNDS {
        if pending(None).is_empty() {
            break;
        }
        let Lock::Held(_held) = lock(std::time::Duration::ZERO)? else {
            break;
        };
        settle(None)?;
    }
    Ok(outcome.unwrap_or_default())
}

/// Take the changes that wait into the states they are for, then `own`, whose
/// outcome is returned. For the hook that has the lock.
fn settle(own: Option<(&str, &Change)>) -> Result<Option<Outcome>> {
    let mut left = pending(None);
    let mut outcome = None;
    while let Some(key) = left
        .first()
        .and_then(|(path, _)| context_of(path))
        .or(own.filter(|_| outcome.is_none()).map(|(key, _)| key))
        .map(str::to_owned)
    {
        let others = left.partition_point(|(path, _)| context_of(path) == Some(&key));
        let taken: Vec<_> = left.drain(..others).collect();
        let before = stored(&key);
        let mut state = before.clone();
        for (_, change) in &taken {
            change.apply(&mut state);
        }
        // A start marks the context as recent for cleanup, whoever takes it in.
        let is_start = |change: &Change| matches!(change, Change::Started { .. });
        let mut started = taken.iter().any(|(_, change)| is_start(change));
        if let Some((_, change)) = own.filter(|(k, _)| *k == key) {
            outcome = Some(change.apply(&mut state));
            started |= is_start(change);
        }
        if started || state != before {
            save(&key, &state)?;
        }
        // The oldest first: if this process dies here, those that remain are
        // the last ones, and taking them in again gives the same state (but for
        // the count of a failure, which may be one too many).
        for (path, _) in taken {
            match fs::remove_file(path) {
                // Removed by a cleanup.
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                done => done?,
            }
        }
    }
    Ok(outcome)
}

/// Whether the hooks can still change what they remember. Where they cannot, a
/// compaction left no trace, and what the state calls shown may be gone.
pub fn writable() -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let path = folder()
            .ok()
            .and_then(|f| std::ffi::CString::new(f.as_os_str().as_bytes()).ok());
        // SAFETY: a valid C string, only read.
        path.is_some_and(|path| unsafe { libc::access(path.as_ptr(), libc::W_OK) } == 0)
    }
    #[cfg(not(unix))]
    true
}

/// Drop the state of a context, best effort.
pub fn forget(key: &str) {
    if let Ok(folder) = folder() {
        let _ = fs::remove_file(folder.join(key));
    }
}

/// The full key of the one context whose key starts with `prefix` (at least
/// `PREFIX` hex characters), or None.
pub fn find(prefix: &str) -> Option<String> {
    if prefix.len() < PREFIX || !prefix.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let prefix = prefix.to_ascii_lowercase();
    let mut found = fs::read_dir(folder().ok()?)
        .ok()?
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|name| name.len() == 64 && name.starts_with(&prefix));
    let first = found.next()?;
    found.next().is_none().then_some(first)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seen_outputs_are_bounded_and_refreshed() {
        let mut state = State::default();
        for i in 0..MAX_SEEN + 10 {
            state.remember(&format!("{i:016x}"));
        }
        assert_eq!(state.seen.len(), MAX_SEEN);
        assert!(!state.saw(&format!("{:016x}", 0)));
        assert!(state.saw(&format!("{:016x}", MAX_SEEN + 9)));
        // Seeing an output again makes it the most recent.
        state.remember(&format!("{:016x}", 10));
        assert_eq!(state.seen.last().unwrap(), &format!("{:016x}", 10));
        assert_eq!(state.seen.len(), MAX_SEEN);
    }

    #[test]
    fn prompt_anchors_keep_specific_terms_only() {
        let prompt = "Why does `parse_header` fail on src/net/http.rs? The \
            HttpClient says \"connection reset by peer\" with E0502 near line 4127, \
            see l'agent's 'retry-policy' and config.yaml. Fix It Now.";
        assert_eq!(
            prompt_anchors(prompt),
            [
                "parse_header",
                "src/net/http.rs",
                "HttpClient",
                "connection reset by peer",
                "E0502",
                "retry-policy",
                "config.yaml",
            ]
        );
        assert!(prompt_anchors("ok, do it now please").is_empty());
        let many: String = (0..100).map(|i| format!("term_{i} ")).collect();
        let kept = prompt_anchors(&(many + "term_70"));
        assert_eq!(kept.len(), MAX_ANCHORS);
        // The newest, one written again included.
        assert_eq!(kept[0], "term_68");
        assert_eq!(kept[MAX_ANCHORS - 2..], ["term_99", "term_70"]);
        let long = format!("\"{}\"", "x".repeat(65));
        assert!(prompt_anchors(&long).is_empty()); // Numbers and tool call ids match by accident; a host notification
        // is no task.
        assert_eq!(
            prompt_anchors("see toolu_01AbCdEf at line 2655 in 2026, \"106\" and fix_it"),
            ["fix_it"]
        );
        assert!(
            prompt_anchors("<task-notification>\n<task-id>a1</task-id> parse_header 2655")
                .is_empty()
        );
    }

    #[test]
    fn newer_anchors_replace_the_oldest() {
        let mut state = State::default();
        state.anchor((0..31).map(|i| format!("old_{i}")).collect());
        state.anchor(vec!["old_0".into(), "new_a".into(), "new_b".into()]);
        assert_eq!(state.anchors.len(), MAX_ANCHORS);
        assert_eq!(state.anchors[..2], ["old_2", "old_3"]);
        assert_eq!(
            state.anchors[MAX_ANCHORS - 3..],
            ["old_0", "new_a", "new_b"]
        );
    }

    #[test]
    fn failures_are_counted_per_turn_and_bounded() {
        let mut state = State::default();
        assert_eq!(state.failed("a"), 1);
        assert_eq!(state.failed("b"), 1);
        assert_eq!(state.failed("a"), 2);
        for i in 0..MAX_FAILURES {
            state.failed(&format!("x{i}"));
        }
        assert_eq!(state.failures.len(), MAX_FAILURES);
        assert_eq!(state.failed("a"), 1, "the oldest signature was forgotten");
        state.nudged = true;
        state.new_turn();
        assert!(state.failures.is_empty() && !state.nudged);
    }

    #[test]
    fn states_written_before_loop_counting_still_read() {
        let old = br#"{"mode":"default","seen":["00112233445566ff"],"anchors":["x_y"]}"#;
        let state: State = serde_json::from_slice(old).unwrap();
        assert_eq!(state.anchors, ["x_y"]);
        assert!(state.failures.is_empty() && !state.nudged);
        // An unused counter adds nothing to the file.
        assert_eq!(serde_json::to_vec(&state).unwrap(), old);
    }

    #[test]
    fn a_subagent_has_its_own_context() {
        assert_eq!(key("s", None), digest(b"s"));
        assert_eq!(key("s", Some("")), digest(b"s"));
        assert_ne!(key("s", Some("a1")), key("s", None));
        assert_ne!(key("s", Some("a1")), key("s", Some("a2")));
    }
}
