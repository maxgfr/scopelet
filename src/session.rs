//! Private per-context hook state, one file per conversation context under
//! `<config>/sessions/`: the response mode last announced, the outputs already
//! shown in that context and the relevance anchors of its prompts. A
//! subagent is a context of its own. Nothing here reaches the event journal.
use crate::{integration::Preference, store::digest};
use anyhow::Result;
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

/// The terms of a prompt an output line is likely to contain, in order of
/// first appearance: quoted text, paths and file names, identifiers in
/// snake_case or CamelCase and error codes. Deterministic and literal; 3 to
/// 64 bytes each, at most `MAX_ANCHORS`. A bare number (a line, a count, a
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
        if !incidental(term)
            && ANCHOR_BYTES.contains(&term.len())
            && !terms.iter().any(|t| t == term)
        {
            terms.push(term.to_owned());
        }
        if terms.len() == MAX_ANCHORS {
            break;
        }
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

/// The state of a context; a missing or unreadable file is a fresh context.
/// Earlier versions stored the bare mode, which is read as such.
pub fn load(key: &str) -> State {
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

pub fn save(key: &str, state: &State) -> Result<()> {
    crate::integration::write_atomic(&folder()?.join(key), &serde_json::to_vec(state)?)
}

/// How long a hook waits for another hook's update before going ahead
/// without the lock: a hook never blocks on another.
const LOCK_WAIT: std::time::Duration = std::time::Duration::from_millis(100);

/// An advisory lock on the sessions directory, released when dropped (or
/// when its process dies). None when it cannot be had in `LOCK_WAIT`.
#[cfg(unix)]
fn lock() -> Option<fs::File> {
    use std::os::fd::AsRawFd;
    let folder = folder().ok()?;
    let directory = fs::File::open(&folder).ok()?;
    let started = std::time::Instant::now();
    loop {
        if unsafe { libc::flock(directory.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Some(directory);
        }
        // Only a lock another hook holds is worth waiting for: a filesystem
        // without `flock` answers otherwise, and waiting would only cost
        // every update the whole delay.
        let held = std::io::Error::last_os_error().kind() == std::io::ErrorKind::WouldBlock;
        if !held || started.elapsed() >= LOCK_WAIT {
            return None;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
}
#[cfg(not(unix))]
fn lock() -> Option<fs::File> {
    None
}

/// Read a context's state, change it and write it back as one step, and
/// return what `change` returned. The hooks of one context run side by side
/// (parallel tool calls, a subagent next to its session): each used to load
/// the state, work, then save, so one's write erased what another had just
/// remembered. The state is written only when it changed, or when `always`
/// asks for it (a session start marks the context as recent for cleanup).
pub fn update<R>(key: &str, always: bool, change: impl FnOnce(&mut State) -> R) -> Result<R> {
    let _held = lock();
    let mut state = load(key);
    let before = state.clone();
    let result = change(&mut state);
    if always || state != before {
        save(key, &state)?;
    }
    Ok(result)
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
        assert_eq!(prompt_anchors(&many).len(), MAX_ANCHORS);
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
