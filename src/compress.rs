//! Recoverable presentation. Selection borrows evidence; storage follows acceptance.
use crate::{clean, compact_table, encoding, model::*, sources::Parsed, store::Store};
use anyhow::{Result, ensure};
use std::{borrow::Cow, collections::BTreeSet, path::PathBuf, sync::LazyLock};

/// Line texts and templates are hashed by the megabyte; the default
/// hasher is built for untrusted keys and costs several times more.
type HashMap<K, V> = foldhash::HashMap<K, V>;
type HashSet<K> = foldhash::HashSet<K>;

pub const DEFAULT_BUDGET: usize = 4096;
pub const SMALL: usize = 2048;
/// A JSON document (one object or array, such as `gh pr view --json`) up to
/// this size is never shown in part, whatever its profile: a partial view
/// cuts its string fields, the part an API answer is usually read for. It
/// stays exact unless a complete view (a lossless table) is smaller.
pub const JSON_SMALL: usize = 8 * 1024;
/// Line limit of explicit compact queries: selection memory grows with the
/// number of units.
pub const MAX_LINES: usize = 100_000;
/// Automatic compression's light units keep its peak resident size under
/// 128 MB up to this many lines (measured with
/// `bench/performance.py --stress`).
pub const AUTO_MAX_LINES: usize = 250_000;

// Selection tuning. These are judgement calls, not derived constants: they
// were chosen to behave well on the shared fixtures in `bench/content.py` and
// are pinned by `tests/content_gate.rs`, so changing one has to be re-measured
// there rather than argued from first principles.
//
/// Longest prefix kept of a line cut by the budget. Matches the ultra-mode cut
/// in `render.rs` so both abridgements look the same to a reader.
const TRUNCATED_PREFIX: usize = 1024;
/// A repeated line inside a diagnostic's context stays in source order below
/// this count, so a short stutter next to an error still reads as a sequence.
const FOLD_IN_CONTEXT: usize = 8;
/// Lines of one template before a number in it can have a usual value, and
/// the share of them below which a value is rare, as a divisor.
const ODD_MIN_LINES: u32 = 10;
const ODD_SHARE: u32 = 10;
/// Values a number may take and still be a state (a status, an exit code)
/// rather than a counter; also the rare values one template shows apart.
const ODD_VALUES: usize = 8;
/// Lines of one template that count no failure, below which each is shown: a
/// number among fewer has too few values followed (a quarter of the lines) for
/// all the rare ones to be told apart.
const ZEROS_MIN_LINES: u32 = 4 * ODD_VALUES as u32;
/// Values so few that a number taking them is a state however its lines are
/// shared out: a flag, or an exit code that is 0, 1 or 2.
const STATE_VALUES: usize = 3;
/// Smallest record in which "almost everything repeats" is a meaningful claim.
const FOLD_MAJORITY_MIN_LINES: usize = 20;
/// Share of a record that must be folded before its singletons are promoted,
/// in tenths.
const FOLD_MAJORITY_TENTHS: usize = 9;
/// Share of the budget ordinary lines may take beside diagnostics they cannot
/// all fit into, as a divisor.
const ORDINARY_SHARE: usize = 4;
/// How far a trivial or diff context line glues to the line it belongs with:
/// the three lines of context Git shows around a change.
const GLUE_REACH: usize = 3;
/// Consecutive plain lines needed before a range block pays for its header.
const BLOCK_MIN_LINES: usize = 3;
/// Lines of one kind (one phrase, one hint) that rank up together. Beyond
/// that many they are a flood, which its first and last line stand for.
const FLOOD: usize = 8;
/// Programs a flood may come from and still be told apart, each by its first
/// and last line.
const FLOOD_PROGRAMS: usize = 4;
/// Share of the budget lines may take because of a phrase, a hint or a rare
/// number, each, as a divisor: each says less than an explicit error and its context.
const LEAD_SHARE: usize = 4;
/// Bytes a line's label takes, roughly, to weigh a line before it has one.
const LABEL_ROOM: usize = 24;
/// Passes that re-spend the bytes range blocks saved. Each pass can only add
/// units, and rendering is measured after each, so this bounds work rather
/// than correctness.
const REFILL_PASSES: usize = 4;
static SCOPELET_MARKER: LazyLock<memchr::memmem::Finder<'static>> =
    LazyLock::new(|| memchr::memmem::Finder::new("[scopelet "));
static PERSISTED_MARKER: LazyLock<memchr::memmem::Finder<'static>> =
    LazyLock::new(|| memchr::memmem::Finder::new("<persisted-output>"));
/// Diagnostic vocabulary: diagnostics and summaries that decide an outcome.
/// Anchored markers stay case-sensitive: their convention is upper case, and
/// matching them loosely turns any line starting with `e ` into a diagnostic.
/// So do error and exception type names (`TypeError`, `KeyError`,
/// `NullPointerException`), whose convention is a capitalized identifier.
/// Word boundaries, case folding and indentation are ASCII: the vocabulary is
/// ASCII, Unicode boundaries cost a slower engine on every line, and Unicode
/// classes and folding cost compiling a larger one on every call (every hook
/// is a new process).
static STRONG: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(&format!(
        r"(?i-u:\b({WORDS}|{PHRASES})\b)|(?-u:\b[A-Z][A-Za-z]*(Error|Exception)\b)|(?-u:\b({NAMES})\b)|(?i-u:\b[1-9][0-9]* failures(\s*$|[,.;)]))|npm ERR!|^(?-u:\s*)(FAIL|FAILED|--- FAIL|E {{2,}}|E: |FATAL|CONFLICT \(|not ok |! \[rejected\]|×|✕|✗|✖)"
    ))
    .unwrap()
});
/// The part of `STRONG` that says by itself that something failed. The rest
/// are phrases: evidence as well, but each may come once per file, so they
/// rank behind these and many of one kind count as one (`leads`).
static EXPLICIT: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(&format!(
        r"(?i-u:\b({WORDS})\b)|(?-u:\b[A-Z][A-Za-z]*(Error|Exception)\b)|npm ERR!|^(?-u:\s*)(FAIL|FAILED|--- FAIL|E {{2,}}|FATAL|×|✕|✗|✖)"
    ))
    .unwrap()
});
const WORDS: &str = "error|errors|failed|failure|panic|panicked|exception|traceback|fatal|assertionerror|caused by|test result|tests? passed|tests? failed";
/// How tools report a failure without any of those words: the shell and the
/// kernel, linkers, package managers, a plan that destroys. Only phrases a
/// run that went well does not print, with a count or a code that is not 0.
const PHRASES: &str = "segmentation fault|core dumped|undefined reference|undefined symbols?|symbol\\(s\\) not found|command not found|no such file or directory|permission denied|access denied|connection refused|operation timed out|timed out after|out of memory|oomkilled|killed process|terminate called|(?:exit|exited with) (?:code|status):? [1-9][0-9]*|failures[:=] ?[1-9][0-9]*|[1-9][0-9]* (?:[a-z]+ )*vulnerabilit(?:y|ies)|crashloopbackoff|imagepullbackoff|errimagepull|must be replaced|will be destroyed";
/// Codes and levels written in upper case.
const NAMES: &str = "CRITICAL|ERR_[A-Z0-9_]+|ENOENT|EACCES|EPERM|EADDRINUSE|ECONNREFUSED|ECONNRESET|ETIMEDOUT|ENOSPC|ENOMEM";
/// Advisory lines: shown once per template, never ahead of a diagnostic.
/// A passing test is not an advisory. Listing it here grouped every `PASS`
/// line by exact text, which stopped a suite of passes from folding and let
/// them crowd out the failure's own detail.
static WEAK: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"(?i-u:\b(warning|warn|deprecated|deprecation)\b)").unwrap()
});
/// Words of a line that something went wrong on, said in too many ways to
/// list: `Connection reset by peer`, `Bad credentials`, `Module not found`.
/// They are found in ordinary prose too, so such a line only goes before the
/// ordinary ones: after every diagnostic and its context, and without the
/// limit a diagnostic puts on the rest of the view.
static HINT: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"(?i-u:\b(cannot|can't|could not|couldn't|unable|not (found|allowed|permitted|authorized|recognized|installed|supported|implemented|responding|connected|empty)|no (space|such|route|module|match|child|buffer)|refused|rejected|denied|unauthorized|forbidden|expired|killed|terminated|aborted|cancell?ed|crash(es|ed)?|broken|corrupt(ed)?|reset by peer|missing|invalid|illegal|bad|wrong|incorrect|unexpected|unknown|unmet|unreachable|unhealthy|unavailable|mismatch|diverged|conflict|exceeded|too (many|long|large|small)|timed? ?out|already (in use|exists)|is required|stale|overflow|deadlock|race|failing|fail|loss|lost|down)\b)").unwrap()
});
/// Stack frames: context for a diagnostic, wherever they are. JavaScript and
/// Python frames, Java's `at pkg.Class.method(File.java:N)`, Go's
/// `file.go:N +0x1d` and rustc's `--> file:line:col` locations. Indentation
/// and line numbers are ASCII; a Java identifier keeps Unicode `\w`.
static FRAME: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r#"^(?-u:\s+)at .*\(.*:[0-9]+:[0-9]+\)|^(?-u:\s+)File ".*", line [0-9]+|^(?-u:\s+)at [\w$.<>/-]+\([^()]*\)(?-u:\s*)$|\.go:[0-9]+ \+0x[0-9a-f]+|^(?-u:\s*)--> \S+:[0-9]+:[0-9]+"#).unwrap()
});
/// A file extension at the end of a token: `.rs`, `.py`, `.java`.
static EXTENSION: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"\.[A-Za-z][A-Za-z0-9]{0,4}$").unwrap());

/// Whether a vocabulary pattern matches the line outside a name. A word
/// inside a path (`src/errors/e1.rs`), a module path (`Error::new`) or a file
/// name (`failure.py`) names something; it does not report an outcome.
fn diagnostic(pattern: &regex::Regex, line: &str) -> bool {
    outcome(pattern, line).is_some()
}

/// What precedes the number of a count: nothing, punctuation, or a word that
/// ends another count (`9 passed 0 failed`) or announces one. After any other
/// word the number is a name (`job 0 failed`), and so is one inside a token
/// (`12:0  error`).
static BEFORE_COUNT: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(
        r"(?i-u:(?:^|[,;|(\[{]|\b(?:and|with|found|were|had|total|passed|skipped|ignored|ok|succeeded|successful|warnings?|errors?|failures?|failed)[:,]?)\s*)$",
    )
    .unwrap()
});
/// What follows the number of a count: the end, punctuation, or the label of
/// the next one.
static AFTER_COUNT: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(
        r#"^(?-u:0(?:\s*(?:$|[,;|)\]}])|\.(?:\s|$)|\s+[A-Za-z]+(?:\([a-z]\))?["']?\s*[:=]))"#,
    )
    .unwrap()
});

/// What follows the word of `0 errors`: the end, punctuation, more words or
/// another count of none. After a number, or any mark that gives the word a
/// value of its own (`errors=4`, `errors: 4`, `errors -> 4`), the zero may be
/// the value of the label before it.
static AFTER_NONE: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(
        r#"^(?-u:(?:\(s\))?["']?(?:\s*(?:$|[,;|)\]}]|[.!](?:\s|$))|\s+(?:[A-Za-z(]|0(?:$|[\s,;|)\]}]))))"#,
    )
    .unwrap()
});
/// The same after `label: 0 errors`: only what ends a count.
static ENDS_NONE: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r#"^(?-u:(?:\(s\))?["']?\s*(?:$|[,;|)\]}]|[.!](?:\s|$)))"#).unwrap()
});

/// Whether the vocabulary word at `at` counts nothing: `0 failed`, `0 errors`,
/// `errors: 0`, `failed=0`, `0 Error(s)`. What a run that went well prints on
/// every line is no diagnostic; as one it hid the line that counts three.
/// `KeyError: 0` and `error: 0` are messages. In `warnings=0 errors=4` the zero
/// is the value of the label before it; where the punctuation leaves both
/// readings open the word keeps its meaning, since one more line costs less
/// than a failure nobody sees.
fn counts_nothing(line: &str, at: std::ops::Range<usize>) -> bool {
    let word = line[at.clone()].trim_start();
    let is = |words: &[&str]| words.iter().any(|w| word.eq_ignore_ascii_case(w));
    let plural = is(&["errors", "failed", "tests failed", "test failed"]);
    if !plural && !is(&["error", "failure", "fatal", "panic", "exception"]) {
        return false;
    }
    let before = line[..at.end - word.len()].trim_end();
    let after = &line[at.end..];
    if let Some(head) = before.strip_suffix('0')
        && !head.ends_with(|c: char| c.is_alphanumeric() || "._-/:".contains(c))
        && (is(&["errors", "tests failed"]) || BEFORE_COUNT.is_match(head))
        && match head.trim_end().chars().next_back() {
            Some('=' | '>') => false,
            Some(':') => ENDS_NONE.is_match(after),
            _ => AFTER_NONE.is_match(after),
        }
    {
        return true;
    }
    let after = after.strip_prefix("(s)").unwrap_or(after);
    let quoted = after.strip_prefix(['"', '\'']);
    let after = quoted.unwrap_or(after).trim_start();
    let count = after.strip_prefix('=').or_else(|| {
        let labels = plural || quoted.is_some();
        after.strip_prefix(':').filter(|_| labels)
    });
    count.is_some_and(|count| AFTER_COUNT.is_match(count.trim_start()))
}

/// Add to `key` which whole numbers of the line are zero.
fn zero_counts_into(line: &str, key: &mut String) {
    let bytes = line.as_bytes();
    let digit = |at: usize| bytes.get(at).is_some_and(u8::is_ascii_digit);
    // Part of a name (`host-3`, `x86`), a duration (`0.35s`) or a time (`12:00`).
    let named = |at: usize| {
        let byte = bytes.get(at);
        byte.is_some_and(|b| b.is_ascii_alphabetic() || b"_-".contains(b))
    };
    let joins = |at: usize| bytes.get(at).is_some_and(|b| b".:".contains(b));
    key.push('\0');
    let mut at = 0;
    while at < bytes.len() {
        let run = (at..bytes.len()).take_while(|&i| digit(i)).count();
        if run == 0 {
            at += 1;
            continue;
        }
        let end = at + run;
        let before = at > 0 && (named(at - 1) || joins(at - 1) && at > 1 && digit(at - 2));
        if !before && !named(end) && !(joins(end) && digit(end + 1)) {
            let zero = bytes[at..end].iter().all(|&b| b == b'0');
            key.push(if zero { '0' } else { '1' });
        }
        at = end;
    }
}

/// The first words of the line for which `diagnostic` holds.
fn outcome<'t>(pattern: &regex::Regex, line: &'t str) -> Option<&'t str> {
    reported(pattern, line).ok()
}

/// The same; without any, whether the line holds a count of none.
fn reported<'t>(pattern: &regex::Regex, line: &'t str) -> Result<&'t str, bool> {
    let mut none = false;
    // The end of the last name found: what else matches inside it is as much
    // a part of it, and one long name is read once.
    let mut named = 0;
    // So is one long word that counts nothing many times (`"failed":0,...`):
    // the word the last match ended in, and what the last token was.
    let mut word = 0..0;
    let mut last = (0..0, false);
    let found = pattern.find_iter(line).find(|m| {
        if m.end() <= named {
            return false;
        }
        let start = m.start() + (m.as_str().len() - m.as_str().trim_start().len());
        let begin = if start < word.end {
            word.start
        } else {
            line[word.end..start]
                .rfind(char::is_whitespace)
                .map_or(word.end, |i| {
                    let i = word.end + i;
                    i + line[i..].chars().next().unwrap().len_utf8()
                })
        };
        if m.end() > word.end {
            let end = line[m.end()..]
                .find(char::is_whitespace)
                .map_or(line.len(), |i| m.end() + i);
            let inside = &line[begin..m.end()];
            let from = inside.char_indices().rfind(|(_, c)| c.is_whitespace());
            word = from.map_or(begin, |(i, c)| begin + i + c.len_utf8())..end;
        }
        let end = word.end;
        if last.0 != (begin..end) {
            let token = &line[begin..end];
            let name =
                token.trim_end_matches(|c: char| c.is_ascii_digit() || ":,;)]}'\"`".contains(c));
            let reports =
                !(token.contains('/') || token.contains("::") || EXTENSION.is_match(name));
            last = (begin..end, reports);
        }
        let reports = last.1;
        named = if reports { named } else { end };
        let nothing = reports && counts_nothing(line, m.range());
        none |= nothing;
        reports && !nothing
    });
    found.map(|m| m.as_str()).ok_or(none)
}

/// A line as a view shows it, and whether overwritten text was left out.
pub(crate) fn shown_line(line: &str) -> (Cow<'_, str>, bool) {
    clean::line_view_keeping(line, |text| {
        if diagnostic(&STRONG, text) {
            Some(0)
        } else {
            diagnostic(&WEAK, text).then_some(1)
        }
    })
}

/// A phrase of `STRONG` alone, which `EXPLICIT` does not confirm: the words
/// that make its kind. A marker written once per result (`not ok`, a level, a
/// conflict) has no kind: each such line is a failure of its own.
fn phrase(line: &str) -> Option<&str> {
    let words = outcome(&STRONG, line).filter(|_| !diagnostic(&EXPLICIT, line))?;
    const OWN: [&str; 5] = ["not ok", "E:", "CONFLICT", "!", "CRITICAL"];
    let own = OWN.iter().any(|m| words.trim_start().starts_with(m));
    Some(if own { line } else { words })
}

/// A line that ranks up for the words it holds, and the bytes it costs.
struct Lead<'t> {
    line: &'t str,
    words: &'t str,
    size: usize,
}

impl<'t> Lead<'t> {
    fn of(line: &'t str, words: &'t str) -> Self {
        let size = line.len().min(TRUNCATED_PREFIX) + LABEL_ROOM;
        Self { line, words, size }
    }
}

/// Which of `lines` do rank up. Lines with the same words say one thing many
/// times: of more than `FLOOD` of them only the first and the last do, or
/// those of each program (a line's first word) when a few printed them all.
/// Together they take at most `room` bytes, from the head and the tail in
/// turn.
fn leads(lines: &[Lead<'_>], mut room: usize) -> Vec<bool> {
    let mut kinds: Vec<Vec<usize>> = Vec::new();
    let mut by_words: HashMap<String, usize> = HashMap::default();
    for (i, line) in lines.iter().enumerate() {
        let next = kinds.len();
        let words = line.words.trim().to_ascii_lowercase();
        let kind = *by_words.entry(words).or_insert(next);
        if kind == next {
            kinds.push(Vec::new());
        }
        kinds[kind].push(i);
    }
    let mut led = vec![false; lines.len()];
    let mut key = String::new();
    for kind in kinds {
        if kind.len() <= FLOOD {
            kind.into_iter().for_each(|i| led[i] = true);
            continue;
        }
        let mut programs: Vec<(String, usize, usize)> = Vec::new();
        for &i in &kind {
            let program = lines[i].line.split_whitespace().next().unwrap_or("");
            clean::template_into(program, &mut key);
            match programs.iter_mut().find(|p| p.0 == key) {
                Some(program) => program.2 = i,
                None => programs.push((key.clone(), i, i)),
            }
            if programs.len() > FLOOD_PROGRAMS {
                programs = vec![(String::new(), kind[0], kind[kind.len() - 1])];
                break;
            }
        }
        for (_, first, last) in programs {
            led[first] = true;
            led[last] = true;
        }
    }
    let leading: Vec<usize> = (0..lines.len()).filter(|&i| led[i]).collect();
    for i in inward(leading.len()).map(|k| leading[k]) {
        match room.checked_sub(lines[i].size) {
            Some(rest) => room = rest,
            None => led[i] = false,
        }
    }
    led
}

/// `0..n` from both ends in turn: 0, n - 1, 1, n - 2...
fn inward(n: usize) -> impl Iterator<Item = usize> {
    (0..n).map(move |k| if k % 2 == 0 { k / 2 } else { n - 1 - k / 2 })
}

/// Conservative detection retained for callers; automatic ingestion reuses parsed values.
pub fn detect(text: &str) -> Format {
    Parsed::detected(text.to_owned()).format()
}

/// Why automatic compression replaced an output or left it unchanged.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    /// At most the exact-size threshold.
    Small,
    NonUtf8,
    /// More lines than automatic selection accepts.
    TooManyLines,
    /// Already a Scopelet view.
    AlreadyCompressed,
    /// The view would not have saved 20% and 512 bytes.
    Savings,
    /// A host's persisted-output preview.
    Persisted,
    Compressed,
    /// Compression failed; the original bytes were kept.
    Error,
    /// Identical to an output already shown in the same context: replaced by
    /// a reference to it.
    Repeat,
}

impl Reason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Small => "small",
            Self::NonUtf8 => "non_utf8",
            Self::TooManyLines => "too_many_lines",
            Self::AlreadyCompressed => "already_compressed",
            Self::Savings => "savings",
            Self::Persisted => "persisted",
            Self::Compressed => "compressed",
            Self::Error => "error",
            Self::Repeat => "repeat",
        }
    }
}

/// The outcome of one automatic compression, for the local event journal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decision {
    pub reason: Reason,
    /// The artifact and original stored, when the output was replaced.
    pub artifact: Option<String>,
    pub blob: Option<String>,
    /// Lines were ranked up for containing a relevance anchor.
    pub anchored: bool,
}

impl Decision {
    fn unchanged(reason: Reason) -> Self {
        Self {
            reason,
            artifact: None,
            blob: None,
            anchored: false,
        }
    }
}

/// Share of the budget, as a divisor, that units ranked up by an anchor may
/// take: a term found on every line cannot flood the view.
const ANCHOR_SHARE: usize = 3;

/// Literal terms that mark a line as relevant to the task: the prompt's and the command's. A unit containing one ranks with first
/// diagnostics (tier 3) while anchored units fit `ANCHOR_SHARE` of the
/// budget. The view depends on them; the artifact does not.
struct Anchoring<'a> {
    finders: Vec<memchr::memmem::Finder<'a>>,
    /// Bytes anchored units may still take.
    left: usize,
    /// Units ranked up so far.
    promoted: usize,
}

impl<'a> Anchoring<'a> {
    fn new(terms: &'a [String]) -> Self {
        Self {
            finders: terms
                .iter()
                .filter(|t| !t.is_empty())
                .map(|t| memchr::memmem::Finder::new(t.as_bytes()))
                .collect(),
            left: 0,
            promoted: 0,
        }
    }
    /// Keep only the terms that single lines out of `text`: one found on
    /// more than half of its lines (a search's own pattern in its results)
    /// would spend the anchored share on whatever comes first.
    fn focus(&mut self, text: &str) {
        if self.finders.is_empty() {
            return;
        }
        let lines = clean::line_count(text);
        self.finders.retain(|finder| {
            let found = text
                .split_inclusive('\n')
                .filter(|line| finder.find(line.as_bytes()).is_some())
                .count();
            found * 2 <= lines
        });
    }
    /// A new selection over `available` bytes.
    fn reset(&mut self, available: usize) {
        self.left = available / ANCHOR_SHARE;
        self.promoted = 0;
    }
    fn matches(&self, text: &str) -> bool {
        self.finders
            .iter()
            .any(|f| f.find(text.as_bytes()).is_some())
    }
    /// Rank a unit up when it contains an anchor and still fits the share.
    fn promote(&mut self, unit: &mut Unit<'_>) {
        if self.finders.is_empty() || unit.priority >= 3 || unit.size > self.left {
            return;
        }
        let found = match &unit.line {
            Some(line) => self.matches(line),
            None => unit
                .record
                .value
                .as_ref()
                .is_some_and(|v| self.matches(&v.to_string())),
        };
        if found {
            // Only a unit ranked below a diagnostic's tier was lifted by
            // the anchor alone.
            unit.anchored |= unit.priority < 2;
            unit.priority = 3;
            self.left -= unit.size;
            self.promoted += 1;
        }
    }
}

/// How one output is compressed: its byte target, the size up to which it
/// stays exact, and whether it is a file being read rather than an outcome.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Shape {
    budget: usize,
    small: usize,
    reading: bool,
    /// The recognized command's profile.
    profile: Option<crate::commands::Profile>,
}

impl Shape {
    /// A recognized command's shape; `budget` overrides its target.
    fn of(profile: Option<crate::commands::Profile>, budget: Option<usize>) -> Self {
        Self {
            budget: budget.unwrap_or(profile.map_or(DEFAULT_BUDGET, |p| p.budget())),
            small: profile.map_or(SMALL, |p| p.small()),
            reading: profile == Some(crate::commands::Profile::FileRead),
            profile,
        }
    }
}

/// `automatic_decision` that journals its decision in the local event
/// journal (`events`). Any failure keeps the original bytes, journaled as
/// `error`, so a hook or wrapper can always return what the command printed.
pub fn automatic_recorded<'a>(
    host: &str,
    bytes: &'a [u8],
    path: Option<PathBuf>,
    profile: Option<crate::commands::Profile>,
    budget: Option<usize>,
) -> Cow<'a, [u8]> {
    automatic_anchored(host, bytes, path, profile, budget, &[])
}

/// `automatic_recorded` that ranks up lines containing one of `anchors`.
pub fn automatic_anchored<'a>(
    host: &str,
    bytes: &'a [u8],
    path: Option<PathBuf>,
    profile: Option<crate::commands::Profile>,
    budget: Option<usize>,
    anchors: &[String],
) -> Cow<'a, [u8]> {
    automatic_journaled(host, None, bytes, path, profile, budget, anchors)
}

/// `automatic_anchored` that journals the program that printed `bytes`.
pub fn automatic_journaled<'a>(
    host: &str,
    program: Option<&str>,
    bytes: &'a [u8],
    path: Option<PathBuf>,
    profile: Option<crate::commands::Profile>,
    budget: Option<usize>,
    anchors: &[String],
) -> Cow<'a, [u8]> {
    automatic_read(host, program, bytes, path, profile, budget, anchors, &[])
}

/// `automatic_journaled` of an output that is `files` read whole, in order:
/// each file's name as the command gave it and its length in `bytes`, which
/// they cover exactly. A read of several files too large to show whole keeps
/// whole files and says which file every line shown comes from
/// (`files_view`); with fewer than two files, or files that do not cover
/// `bytes`, it is `automatic_journaled`.
#[allow(clippy::too_many_arguments)]
pub fn automatic_read<'a>(
    host: &str,
    program: Option<&str>,
    bytes: &'a [u8],
    path: Option<PathBuf>,
    profile: Option<crate::commands::Profile>,
    budget: Option<usize>,
    anchors: &[String],
    files: &[(String, usize)],
) -> Cow<'a, [u8]> {
    let shape = Shape::of(profile, budget);
    let (output, decision) = automatic_with(bytes, shape, program, anchors, files, || {
        Store::open(path.clone())
    })
    .unwrap_or_else(|_| (Cow::Borrowed(bytes), Decision::unchanged(Reason::Error)));
    if !bytes.is_empty() {
        crate::events::record(
            path,
            crate::events::Event {
                host: host.into(),
                profile: profile.map(|p| p.name().into()),
                program: program.map(str::to_owned),
                bytes_in: bytes.len(),
                bytes_out: output.len(),
                reason: Some(decision.reason),
                artifact: decision.artifact.as_deref().map(crate::events::prefix),
                blob: decision.blob.as_deref().map(crate::events::prefix),
                anchored: decision.anchored,
                ..Default::default()
            },
        );
    }
    output
}

/// Automatic compression of `bytes`, with the decision it made and no
/// journal entry: the profile's budget unless `budget` is given and, for a
/// file read, no diagnostic ranking (a word like `error` in source code is
/// not an outcome). The store is not opened for a rejected or ineligible
/// substitution.
pub fn automatic_decision<'a>(
    bytes: &'a [u8],
    path: Option<PathBuf>,
    profile: Option<crate::commands::Profile>,
    budget: Option<usize>,
) -> Result<(Cow<'a, [u8]>, Decision)> {
    automatic_with(bytes, Shape::of(profile, budget), None, &[], &[], || {
        Store::open(path)
    })
}

/// Whether a line of `bytes` starts with this marker. It is only recognized
/// where it is written: a source file quoting `"[scopelet "` is not a view.
fn marked(finder: &memchr::memmem::Finder<'_>, bytes: &[u8]) -> bool {
    finder
        .find_iter(bytes)
        .any(|i| i == 0 || bytes[i - 1] == b'\n')
}

/// Whether this output is a host's preview of one it persisted.
pub(crate) fn is_preview(bytes: &[u8]) -> bool {
    marked(&PERSISTED_MARKER, bytes)
}

fn automatic_with<'a>(
    bytes: &'a [u8],
    shape: Shape,
    program: Option<&str>,
    anchors: &[String],
    files: &[(String, usize)],
    store: impl FnOnce() -> Result<Store>,
) -> Result<(Cow<'a, [u8]>, Decision)> {
    let unchanged = |reason| Ok((Cow::Borrowed(bytes), Decision::unchanged(reason)));
    ensure!(
        (1024..=1024 * 1024).contains(&shape.budget),
        "max_bytes must be 1024..1048576"
    );
    if bytes.len() <= shape.small {
        return unchanged(Reason::Small);
    }
    // Lets the tests check that a panic still leaves the output as it was.
    #[cfg(debug_assertions)]
    if let Some(text) = std::env::var_os("SCOPELET_TEST_PANIC").filter(|text| !text.is_empty()) {
        let found = memchr::memmem::find(bytes, text.as_encoded_bytes());
        assert!(found.is_none(), "test panic");
    }
    if memchr::memchr_iter(b'\n', bytes).count() > AUTO_MAX_LINES {
        return unchanged(Reason::TooManyLines);
    }
    // Existing Scopelet output and host previews are never compressed again.
    if marked(&SCOPELET_MARKER, bytes) {
        return unchanged(Reason::AlreadyCompressed);
    }
    if is_preview(bytes) {
        return unchanged(Reason::Persisted);
    }
    let Ok(text) = std::str::from_utf8(bytes) else {
        return unchanged(Reason::NonUtf8);
    };
    let parsed = Parsed::detected(text.to_owned());
    let json_small = bytes.len() <= JSON_SMALL
        && match &parsed {
            Parsed::Json(value) => value.is_object() || value.is_array(),
            // One that repeats a key is read as text, and is no less whole.
            Parsed::Text(text) => {
                text.trim_start().starts_with(['{', '['])
                    && serde_json::from_str::<serde::de::IgnoredAny>(text).is_ok()
            }
            Parsed::Jsonl(_) => false,
        };
    let format = parsed.format();
    // What `view` refuses below, before each item takes a record's memory.
    if let Parsed::Json(serde_json::Value::Array(items)) = &parsed
        && files.len() < 2
    {
        ensure!(
            items.len() <= AUTO_MAX_LINES,
            "compact input exceeds {AUTO_MAX_LINES} units; use an explicit query"
        );
    }
    let data = Dataset {
        records: parsed.records("input", String::new()),
        notes: vec![SUPPLIED.into()],
        ..Dataset::default()
    };
    // A test view names its failures, then its totals, right below the
    // header. The lines take at most a quarter of the budget; a
    // longer one is left out rather than starving the view of the output it
    // describes.
    let mut action = String::new();
    if shape.profile == Some(crate::commands::Profile::Tests) {
        for line in [failure_line(text), totals_line(text)]
            .into_iter()
            .flatten()
        {
            if (action.len() + line.len()) * 4 <= shape.budget {
                action.push_str(&line);
            }
        }
    }
    let failed = (!action.is_empty()).then_some(action);
    let failed_len = failed.as_ref().map_or(0, String::len);
    let mut anchoring = Anchoring::new(anchors);
    anchoring.focus(text);
    let whole = match files {
        [_, _, ..] => files_view(text, files, shape.budget - failed_len, &Frame::new(&data)),
        _ => None,
    };
    let (mut result, shown) = match whole {
        Some(whole) => whole,
        None => view(
            &data,
            shape.budget - failed_len,
            Some(text),
            AUTO_MAX_LINES,
            Kind::of(shape.profile),
            &mut anchoring,
        )?,
    };
    if let Some(line) = &failed {
        let end = result.find('\n').unwrap() + 1;
        result.insert_str(end, line);
    }
    // A small JSON document is shown whole (a complete table) or not at all.
    if json_small && !result.starts_with(&Frame::new(&data).header(0, 0)) {
        return unchanged(Reason::Small);
    }
    if shown == 0 || result.len() + 512 > bytes.len() || result.len() * 5 > bytes.len() * 4 {
        return unchanged(Reason::Savings);
    }
    let store = store()?;
    // The artifact names the original blob instead of storing every record a
    // second time.
    let (artifact, blob) = store_original(&store, bytes, format)?;
    store.record_last(&artifact, program);
    identify(&mut result, &artifact);
    ensure!(
        result.len() <= shape.budget,
        "compact metadata exceeds budget"
    );
    let decision = Decision {
        reason: Reason::Compressed,
        blob: Some(blob),
        artifact: Some(artifact),
        anchored: anchoring.promoted > 0,
    };
    Ok((Cow::Owned(result.into_bytes()), decision))
}

const SUPPLIED: &str = "Bytes supplied to the compressor; completeness before capture is unknown.";

fn snapshot(blob: String, bytes: usize) -> Snapshot {
    Snapshot {
        source: "input".into(),
        blob,
        bytes,
        local_path: None,
    }
}

/// Store supplied bytes and the schema-2 artifact that names them as the
/// records of `format`; returns (artifact, blob). The same bytes always
/// yield the same artifact, whether a view or a repeat reference stored it.
fn store_original(store: &Store, bytes: &[u8], format: Format) -> Result<(String, String)> {
    let blob = store.put("blob", bytes)?;
    let data = Dataset {
        notes: vec![SUPPLIED.into()],
        snapshots: vec![snapshot(blob.clone(), bytes.len())],
        ..Dataset::default()
    };
    let artifact = store.put_json(&DatasetRef::new(
        &data,
        RecordsRef {
            blob: blob.clone(),
            format,
            source: "input".into(),
        },
    ))?;
    Ok((artifact, blob))
}

/// The reference that replaces an output already shown in the same context.
fn repeat_marker(id: &str, lines: usize) -> String {
    format!(
        "{PREFIX}{id} repeat: identical to output already shown in this conversation ({lines} lines)]\n"
    )
}

/// Replace output identical to one already shown in this context by a
/// reference to it, journaled as `repeat`. The original is stored as a view's
/// would be, so `expand` recovers it even when the first occurrence passed
/// through unchanged. None when it cannot be stored or is not UTF-8: the
/// caller then treats the output as new.
pub fn repeat_recorded(
    host: &str,
    program: Option<&str>,
    bytes: &[u8],
    path: Option<PathBuf>,
    profile: Option<crate::commands::Profile>,
) -> Option<Vec<u8>> {
    let text = std::str::from_utf8(bytes).ok()?;
    let format = Parsed::detected(text.to_owned()).format();
    let store = Store::open(path.clone()).ok()?;
    let (artifact, blob) = store_original(&store, bytes, format).ok()?;
    store.record_last(&artifact, program);
    let marker = repeat_marker(short_id(&artifact), clean::line_count(text)).into_bytes();
    crate::events::record(
        path,
        crate::events::Event {
            host: host.into(),
            profile: profile.map(|p| p.name().into()),
            program: program.map(str::to_owned),
            bytes_in: bytes.len(),
            bytes_out: marker.len(),
            reason: Some(Reason::Repeat),
            artifact: Some(crate::events::prefix(&artifact)),
            blob: Some(crate::events::prefix(&blob)),
            ..Default::default()
        },
    );
    Some(marker)
}

/// The compact view of an explicit query's result, stored whole as its
/// artifact.
pub fn compact(data: &Dataset, store: &Store, budget: usize) -> Result<String> {
    // Room for each text's lines behind their labels: one that fits is shown as
    // it is, but for its identical lines.
    let whole = data.records.iter().fold(0usize, |size, r| {
        let labels = 2 * clean::line_count(&r.text) + r.source.len() + 64;
        size.saturating_add(r.text.len() + labels)
    });
    let kind = Kind {
        similar_on_overflow: whole <= budget,
        ..Kind::default()
    };
    let (mut text, _) = view(
        data,
        budget,
        None,
        MAX_LINES,
        kind,
        &mut Anchoring::new(&[]),
    )?;
    let id = store.put_json(data)?;
    identify(&mut text, &id);
    Ok(text)
}

/// Write the stored artifact's reference into a view's header. Only our
/// header is substituted, never placeholder-looking text in original evidence.
fn identify(text: &mut String, artifact: &str) {
    let at = PREFIX.len();
    let id = short_id(artifact);
    text.replace_range(at..at + id.len(), id);
}

/// Hex characters of the artifact hash a header shows: unique in any local
/// cache, and `expand` fails loudly rather than guess when it is not. It
/// resolves the ID like any unique prefix of 8 or more characters.
const SHORT_ID: usize = 12;
/// Every view and repeat reference starts with this and its ID. `v5` names
/// the format since compact-v5 introduced it; earlier views read `v4` or
/// `compact-vN`.
const PREFIX: &str = "[scopelet v5 ";
const PLACEHOLDER_ID: &str = "000000000000";

/// The first hex characters of a reference a header shows, or the
/// placeholder.
fn short_id(reference: &str) -> &str {
    let hash = reference.split_once(':').map_or(reference, |(_, h)| h);
    hash.get(..SHORT_ID).unwrap_or(PLACEHOLDER_ID)
}

/// The single line that frames a view: its short artifact ID, whether the
/// display is complete or how many units it omits, and `scan_complete=false`
/// only when the source scan was incomplete. There is no footer, and no
/// recovery syntax: the session guidance carries it.
/// `abridged` counts units shown only in part (a line cut behind
/// `text_truncated`, a record shown without some of its fields): a view with
/// any is not complete either.
fn header(id: &str, omitted: usize, abridged: usize, scan_complete: bool) -> String {
    let scan = if scan_complete {
        ""
    } else {
        " scan_complete=false"
    };
    let abridged = if abridged > 0 {
        format!(" abridged={abridged}")
    } else {
        String::new()
    };
    if omitted == 0 && abridged.is_empty() {
        format!("{PREFIX}{id}{scan} complete]\n")
    } else {
        format!("{PREFIX}{id}{scan} omitted={omitted}{abridged}; gaps are not absence]\n")
    }
}

struct Unit<'a> {
    record: &'a Record,
    /// Displayed text of a text unit; JSON units serialize their value.
    line: Option<Cow<'a, str>>,
    /// Label and metadata before the text.
    label: Label,
    /// Original length of a line cut behind `text_truncated`; 0 when whole.
    truncated: usize,
    /// Text a carriage return overwrote is not shown.
    rewritten: bool,
    /// Bytes the unit takes as written, label included.
    size: usize,
    priority: u8,
    /// Ranked up by a phrase, not by an explicit error: it goes after the
    /// rest of its tier.
    phrase: bool,
    /// Order inside its tier when nonzero: higher first (a diff's files by
    /// change density). Zero keeps head and tail alternation.
    weight: u16,
    /// Ranked up by a relevance anchor or a rare number: relevant, not a
    /// diagnostic.
    anchored: bool,
    /// The result of a test binary that passed: it goes after whatever
    /// failed, and says enough for the passes around it to stay short.
    passed: bool,
    /// Among the first matches of a file, which go before any file's others.
    listed: bool,
    /// The matches of a search this unit stands for in each file, when they
    /// are of several.
    matches: Vec<(String, usize)>,
}

/// The label in front of a unit. Labels are written when the unit is
/// rendered, so building units for a large input allocates no strings.
/// `bare` labels (a view of the one `input` text) leave out `source:`.
enum Label {
    /// A complete label written as is: a JSON record's (empty) or a
    /// generated file's summary.
    Prefix(String),
    /// `source:a`
    Line(usize),
    /// `source:a-b repeat=n`: n contiguous identical lines.
    Run { a: usize, b: usize, n: usize },
    /// `source:a repeat=n last=b`: the same text at n dispersed lines.
    Repeat { a: usize, n: usize, b: usize },
    /// `source:a similar=n last=b`: n lines sharing a template.
    Similar { a: usize, n: usize, b: usize },
}

fn digits(n: usize) -> usize {
    if n == 0 { 1 } else { n.ilog10() as usize + 1 }
}

/// " text_truncated bytes=" before the original line length.
const TRUNCATED_MARK: &str = " text_truncated bytes=";

impl<'a> Unit<'a> {
    /// Whether the rest of the unit's tier is filled before it: a phrase goes
    /// after the explicit errors, and what surrounds the evidence or only
    /// hints at it goes after a rare number.
    fn late(&self) -> bool {
        match self.priority {
            2 | 3 => self.phrase,
            1 => !(self.anchored || self.passed || self.listed),
            _ => false,
        }
    }
    /// A unit shown as its label alone (a generated file's summary).
    fn summary(record: &'a Record, label: String, priority: u8) -> Self {
        Self {
            record,
            size: label.len() + 1,
            line: Some(Cow::Borrowed("")),
            label: Label::Prefix(label),
            truncated: 0,
            rewritten: false,
            priority,
            phrase: false,
            weight: 0,
            anchored: false,
            passed: false,
            listed: false,
            matches: Vec::new(),
        }
    }
    /// A text unit; a line too large for the budget is cut on a character
    /// boundary behind a `text_truncated bytes=N` marker. `raw` yields the
    /// source line and is only called for a line that is cut.
    fn text(
        record: &'a Record,
        label: Label,
        view: Cow<'a, str>,
        raw: impl FnOnce() -> &'a str,
        priority: u8,
        limit: usize,
        bare: bool,
    ) -> Self {
        let label_len = label.len(&record.source, bare);
        let mut unit = Self {
            record,
            size: label_len + 1 + view.len() + 1,
            line: None,
            label,
            truncated: 0,
            rewritten: false,
            priority,
            phrase: false,
            weight: 0,
            anchored: false,
            passed: false,
            listed: false,
            matches: Vec::new(),
        };
        let cap = limit.min(TRUNCATED_PREFIX);
        let bytes = if unit.size > limit {
            clean::body(raw()).len()
        } else {
            0
        };
        let prefix = label_len + TRUNCATED_MARK.len() + digits(bytes) + 1;
        if unit.size <= limit || prefix + 1 >= cap {
            unit.line = Some(view);
            return unit;
        }
        let cut = (0..=cap - prefix - 1)
            .rev()
            .find(|&i| view.is_char_boundary(i))
            .unwrap();
        unit.line = Some(match view {
            Cow::Borrowed(view) => Cow::Borrowed(&view[..cut]),
            Cow::Owned(mut view) => {
                view.truncate(cut);
                Cow::Owned(view)
            }
        });
        unit.truncated = bytes;
        unit.size = prefix + cut + 1;
        unit
    }
    /// Source line of a plain single-line unit that may join a range block.
    fn block(&self) -> Option<usize> {
        match self.label {
            Label::Line(a) if self.truncated == 0 => Some(a),
            _ => None,
        }
    }
    /// Render the unit; `bare` must be what its size was measured with.
    fn append(&self, output: &mut String, bare: bool) {
        if let Some(line) = &self.line {
            let start = output.len();
            self.label.write(&self.record.source, bare, output);
            if self.truncated > 0 {
                output.push_str(TRUNCATED_MARK);
                output.push_str(&self.truncated.to_string());
            }
            if !matches!(self.label, Label::Prefix(_)) {
                output.push(' ');
            }
            output.push_str(line);
            if !line.ends_with('\n') {
                output.push('\n');
            }
            debug_assert_eq!(output.len() - start, self.size, "unit size drifted");
        } else {
            output.push_str(&self.record.source);
            output.push_str(": ");
            output.push_str(&self.record.value.as_ref().unwrap().to_string());
            output.push('\n');
        }
    }
}

impl Label {
    /// Byte length of the label, without the space that follows it.
    fn len(&self, source: &str, bare: bool) -> usize {
        let source = if bare { 0 } else { source.len() + 1 };
        source
            + match *self {
                Self::Prefix(ref prefix) => return prefix.len(),
                Self::Line(a) => digits(a),
                Self::Run { a, b, n } => digits(a) + 1 + digits(b) + " repeat=".len() + digits(n),
                Self::Repeat { a, n, b } => {
                    digits(a) + " repeat=".len() + digits(n) + " last=".len() + digits(b)
                }
                Self::Similar { a, n, b } => {
                    digits(a) + " similar=".len() + digits(n) + " last=".len() + digits(b)
                }
            }
    }
    fn write(&self, source: &str, bare: bool, output: &mut String) {
        use std::fmt::Write;
        if let Self::Prefix(prefix) = self {
            output.push_str(prefix);
            return;
        }
        if !bare {
            output.push_str(source);
            output.push(':');
        }
        // Writing into a String cannot fail.
        let _ = match *self {
            Self::Prefix(_) => unreachable!(),
            Self::Line(a) => write!(output, "{a}"),
            Self::Run { a, b, n } => write!(output, "{a}-{b} repeat={n}"),
            Self::Repeat { a, n, b } => write!(output, "{a} repeat={n} last={b}"),
            Self::Similar { a, n, b } => write!(output, "{a} similar={n} last={b}"),
        };
    }
}

fn signal_value<'v>(
    value: &'v serde_json::Value,
    signal: &dyn Fn(&str) -> bool,
) -> Option<&'v str> {
    match value {
        serde_json::Value::String(s) => signal(s).then_some(s),
        serde_json::Value::Array(a) => a.iter().find_map(|v| signal_value(v, signal)),
        serde_json::Value::Object(o) => o.values().find_map(|v| signal_value(v, signal)),
        _ => None,
    }
}

/// Diagnostic templates already shown, so later occurrences rank lower.
#[derive(Default)]
struct Seen {
    strong: HashSet<String>,
    weak: HashSet<String>,
}

/// Whether this line is the first of its template, recording it if so. The
/// key is copied into the set only when it is new.
fn first_of_template(seen: &mut HashSet<String>, line: &str, key: &mut String) -> bool {
    clean::template_into(line, key);
    if seen.contains(key.as_str()) {
        return false;
    }
    seen.insert(key.clone());
    true
}

fn units<'a>(
    data: &'a Dataset,
    limit: usize,
    kind: Kind,
    anchoring: &mut Anchoring<'_>,
) -> Vec<Unit<'a>> {
    let mut units = Vec::new();
    let mut distinct = BTreeSet::new();
    let mut seen = Seen::default();
    let mut key = String::new();
    // JSON records that rank up by a phrase only, by unit.
    let mut phrases: Vec<(usize, Lead<'_>)> = Vec::new();
    for (ordinal, record) in data.records.iter().enumerate() {
        let Some(value) = &record.value else {
            text_units(record, limit, kind, &mut seen, anchoring, &mut units);
            continue;
        };
        let priority = if ordinal == 0 || ordinal + 1 == data.records.len() {
            4
        } else if let Some(signal) = signal_value(value, &|s| diagnostic(&EXPLICIT, s)) {
            if distinct.insert(signal) { 3 } else { 2 }
        } else {
            if let Some(line) = signal_value(value, &|s| diagnostic(&STRONG, s)) {
                phrases.push((units.len(), Lead::of(line, phrase(line).unwrap_or(line))));
                0
            } else if let Some(line) = signal_value(value, &|s| diagnostic(&WEAK, s)) {
                // As in a text: the first of its template, then the others.
                if first_of_template(&mut seen.weak, line, &mut key) {
                    2
                } else {
                    1
                }
            } else {
                0
            }
        };
        let mut unit = Unit {
            record,
            line: None,
            label: Label::Prefix(String::new()),
            truncated: 0,
            rewritten: false,
            size: encoding::size(value, limit).unwrap_or(limit + 1) + record.source.len() + 3,
            priority,
            phrase: false,
            weight: 0,
            anchored: false,
            passed: false,
            listed: false,
            matches: Vec::new(),
        };
        anchoring.promote(&mut unit);
        units.push(unit);
    }
    let (at, mut lines): (Vec<usize>, Vec<Lead<'_>>) = phrases.into_iter().unzip();
    for (&i, line) in at.iter().zip(&mut lines) {
        line.size = units[i].size;
    }
    for (i, led) in at.into_iter().zip(leads(&lines, limit / LEAD_SHARE)) {
        if led && units[i].priority < 3 {
            units[i].priority = if distinct.is_empty() { 3 } else { 2 };
            units[i].phrase = true;
        }
    }
    units
}

/// Per-line flags, one bit per line: a large input keeps a bit per line and
/// flag instead of a byte.
struct Bits(Vec<u64>);
impl Bits {
    fn new(n: usize) -> Self {
        Self(vec![0; n.div_ceil(64)])
    }
    fn get(&self, i: usize) -> bool {
        self.0[i / 64] >> (i % 64) & 1 == 1
    }
    fn set(&mut self, i: usize) {
        self.0[i / 64] |= 1 << (i % 64);
    }
    fn clear(&mut self, i: usize) {
        self.0[i / 64] &= !(1 << (i % 64));
    }
    fn fill(&mut self, range: std::ops::Range<usize>) {
        for i in range {
            self.set(i);
        }
    }
    fn any(&self, range: std::ops::RangeInclusive<usize>) -> bool {
        range.into_iter().any(|i| self.get(i))
    }
}

/// The rare numbers of the groups in `slots`, whose members share a template:
/// for each group that has some, their places among the template's masked parts
/// and their values. A place that takes few values holds a state, and a value
/// few lines have there is what tells them from the rest: the one `500` among
/// nine hundred `200`. Where most lines have one value, or it takes three at
/// most, any other is as telling however many lines have it: eighty-six
/// `status 1` among six hundred lines are not what `status 0` speaks for.
/// One that takes many holds a counter, a size or an id.
/// Times are neither: the hour turning over is not news. The rarest come
/// first, and their lines take at most `room` bytes over all groups: past that
/// a value stays folded with the others.
fn odd_numbers(
    views: &[Cow<'_, str>],
    first: &[u32],
    owner: &[u32],
    slots: impl Iterator<Item = (u32, u32)>,
    mut room: usize,
) -> HashMap<u32, Vec<(usize, String)>> {
    /// The values seen at one place, each by a line and its range there with
    /// the number of lines that have it; None once they are too many.
    type Values = Option<Vec<(u32, (u32, u32), u32)>>;
    struct Places {
        lines: u32,
        values: Vec<Values>,
        /// Places still followed; none is left soon after a group's first
        /// lines when all its numbers count something.
        live: usize,
        started: bool,
    }
    let mut groups: HashMap<u32, Places> = slots
        .map(|(slot, lines)| {
            let places = Places {
                lines,
                values: Vec::new(),
                live: 0,
                started: false,
            };
            (slot, places)
        })
        .collect();
    let mut odd: HashMap<u32, Vec<(usize, String)>> = HashMap::default();
    if groups.is_empty() {
        return odd;
    }
    let mut copies = vec![0u32; views.len()];
    for &origin in first {
        copies[origin as usize] += 1;
    }
    let (mut key, mut numbers) = (String::new(), Vec::new());
    for (i, view) in views.iter().enumerate() {
        if first[i] as usize != i {
            continue;
        }
        let Some(places) = groups.get_mut(&owner[i]) else {
            continue;
        };
        if places.started && places.live == 0 {
            continue;
        }
        clean::numbers_into(view, &mut key, &mut numbers);
        if !places.started {
            places.started = true;
            let times = clean::timestamps(view);
            places.values = numbers
                .iter()
                .map(|number| {
                    let (start, _) = (*number)?;
                    (!times.iter().any(|t| t.contains(&(start as usize)))).then(Vec::new)
                })
                .collect();
            places.live = places.values.iter().flatten().count();
        }
        for (values, number) in places.values.iter_mut().zip(&numbers) {
            let Some(seen) = values else { continue };
            let text = |line: u32, (start, end): (u32, u32)| {
                &views[line as usize][start as usize..end as usize]
            };
            let known = number.map(|range| {
                let value = text(i as u32, range);
                (range, seen.iter().position(|v| text(v.0, v.1) == value))
            });
            match known {
                Some((_, Some(at))) => seen[at].2 += copies[i],
                Some((range, None)) if seen.len() < ODD_VALUES => {
                    seen.push((i as u32, range, copies[i]))
                }
                _ => {
                    *values = None;
                    places.live -= 1;
                }
            }
        }
    }
    // (lines with the value, slot, place, value, bytes of one of the lines)
    let mut kept: Vec<(u32, u32, usize, String, usize)> = Vec::new();
    for (slot, places) in groups {
        type Rare = Vec<(u32, String, usize)>;
        let mut rare: Vec<(u32, usize, Rare)> = places
            .values
            .into_iter()
            .enumerate()
            .filter_map(|(place, values)| {
                let values = values?;
                // The usual value, the first of them on a tie.
                let usual = (0..values.len()).rev().max_by_key(|&v| values[v].2)?;
                let common = values[usual].2 * 2 >= places.lines;
                // Few lines tell four values of a state from a counter by the
                // one that most of them have.
                let few = (places.lines as usize / 4).max(STATE_VALUES);
                if values.len() > few && !common {
                    return None;
                }
                let state = values.len() <= STATE_VALUES || common;
                let values: Vec<_> = values
                    .into_iter()
                    .enumerate()
                    .filter(|&(at, v)| at != usual && (state || v.2 * ODD_SHARE <= places.lines))
                    .map(|(_, v)| v)
                    .collect();
                let lines = values.iter().map(|v| v.2).sum();
                let texts = values
                    .iter()
                    .map(|&(line, (start, end), count)| {
                        let line = &views[line as usize];
                        let value = line[start as usize..end as usize].to_owned();
                        (count, value, line.len().min(TRUNCATED_PREFIX) + LABEL_ROOM)
                    })
                    .collect::<Rare>();
                (!texts.is_empty()).then_some((lines, place, texts))
            })
            .collect();
        // The rarest first, as many as the group may show apart.
        rare.sort();
        let mut values = 0;
        for (_, place, texts) in rare {
            if values + texts.len() <= ODD_VALUES {
                values += texts.len();
                kept.extend(
                    texts
                        .into_iter()
                        .map(|(count, text, size)| (count, slot, place, text, size)),
                );
            }
        }
    }
    kept.sort();
    for (_, slot, place, text, size) in kept {
        let Some(rest) = room.checked_sub(size) else {
            continue;
        };
        room = rest;
        odd.entry(slot).or_default().push((place, text));
    }
    odd
}

/// Text units work on display copies of the lines (terminal control
/// sequences and carriage-return overwrites removed) while labels stay
/// absolute source lines. Identical lines fold into their first occurrence
/// wherever they are; lines without a diagnostic fold with the lines sharing
/// their template; oversized lines are cut instead of vetoing the view.
///
/// Line indices are `u32` (a capture is at most 32 MiB) and flags are bits,
/// so the working set stays near the units themselves on a large input.
///
/// `kind.file_read`: a file read ranks no line as a diagnostic; anchors still
/// apply. `kind.search`: a file's matches beyond `SEARCH_MATCHES` are shown
/// only with budget to spare (see `search_ranks`). `kind.similar_on_overflow`: a text that fits
/// `limit` with its labels folds identical lines only, since the numbers that
/// tell similar lines apart (counts, ids, statuses) are often the evidence.
/// `kind.bare`: labels leave out `source:`, and sizes are measured so.
///
/// A stack frame or location ranks with the diagnostic it locates when that
/// diagnostic is the first of its template and the nearest nontrivial line
/// above it, within `GLUE_REACH` lines: rustc's `--> file:line:col` under its
/// `error[...]` line, a trace's first frame under its exception. The rule
/// does not chain, so a long trace lifts one frame.
fn text_units<'a>(
    record: &'a Record,
    limit: usize,
    kind: Kind,
    seen: &mut Seen,
    anchoring: &mut Anchoring<'_>,
    units: &mut Vec<Unit<'a>>,
) {
    let reading = kind.file_read;
    const NONE: u32 = u32::MAX;
    struct Group {
        first: u32,
        last: u32,
        count: u32,
        /// Every member is the same text (otherwise members share a template).
        exact: bool,
        context: bool,
        nearby: bool,
        /// A member overwrote text its view leaves out.
        rewritten: bool,
        /// Its lines count no failure.
        zeros: bool,
    }
    let mut views: Vec<Cow<'a, str>> = Vec::with_capacity(clean::line_count(&record.text));
    // Lines whose overwritten text is not shown: shown in part.
    let mut rewritten: Vec<u32> = Vec::new();
    for (i, line) in record.text.split_inclusive('\n').enumerate() {
        let (view, hidden) = shown_line(line);
        if hidden {
            rewritten.push(i as u32);
        }
        views.push(view);
    }
    let n = views.len();
    // A one-byte indent per line and a few labels: a text this size is shown
    // whole once identical lines fold, so nothing similar needs to.
    let exact_only = kind.similar_on_overflow && record.text.len() + 2 * n + 64 <= limit;
    // A test run's per-binary results are its outcome: they never fold
    // together by their numbers, so the results a view shows add up to the
    // run's totals. One that failed ranks with first diagnostics; the others
    // go right after a failure and its detail, which three hundred of them
    // would leave no room for.
    let (mut results, mut passed) = (Bits::new(n), Bits::new(n));
    if kind.tests {
        for (i, view) in views.iter().enumerate() {
            if let Some(result) = CARGO_RESULT.captures(view) {
                results.set(i);
                if view.starts_with("test result: ok") && &result[2] == "0" {
                    passed.set(i);
                }
            }
        }
    }
    // A search shows each file's first matches before any file's others.
    let (later, first_matches) = if kind.search {
        search_ranks(&views, anchoring)
    } else {
        (Bits::new(n), Bits::new(n))
    };
    // Identical text is classified once: `first[i]` is the earliest line with
    // this exact view, and it carries the vocabulary matches and, later, the
    // group for every repetition. A log of the same line five hundred times
    // runs the diagnostic patterns once, not five hundred times.
    let mut first: Vec<u32> = {
        let mut by_text: HashMap<&str, u32> = HashMap::default();
        views
            .iter()
            .enumerate()
            .map(|(i, view)| *by_text.entry(view.as_ref()).or_insert(i as u32))
            .collect()
    };
    // In a unified diff, code that mentions `error` is a change, not a
    // diagnostic. Hunk headers and context lines are glued like trivial
    // lines: they stay beside their changes and only fold with contiguous
    // copies, so a hunk is shown with the change it locates.
    let roles = diff_roles(&views);
    let role = |i: usize| roles.as_ref().map_or(Diff::None, |r| r[i]);
    let (mut strong, mut weak) = (Bits::new(n), Bits::new(n));
    // Lines that only count no failure: a summary, or one line per suite.
    let mut zeros = Bits::new(n);
    // The strong lines that a phrase alone makes so.
    let mut phrases = Bits::new(n);
    // Trivial lines (`}`, a blank line, a `|` gutter) carry no evidence of
    // their own: they stay where they are, between the lines they separate.
    let mut trivial = Bits::new(n);
    {
        let (mut at, mut lines) = (Vec::new(), Vec::new());
        for i in (0..n).filter(|&i| first[i] as usize == i) {
            let view = views[i].as_ref();
            let words = if reading {
                Err(false)
            } else {
                reported(&STRONG, view)
            };
            if words.is_ok() {
                match phrase(view) {
                    Some(words) if role(i) == Diff::None => {
                        at.push(i);
                        lines.push(Lead::of(view, words));
                    }
                    _ => strong.set(i),
                }
            } else if !reading && diagnostic(&WEAK, view) {
                weak.set(i);
            } else if words == Err(true) {
                zeros.set(i);
            } else if is_trivial(view) {
                trivial.set(i);
            }
        }
        let led = leads(&lines, limit / LEAD_SHARE);
        for ((i, line), led) in at.into_iter().zip(&lines).zip(led) {
            if led {
                strong.set(i);
                phrases.set(i);
            } else if diagnostic(&WEAK, line.line) {
                weak.set(i);
            }
        }
    }
    // They count even where every match is a diagnostic too (a search for
    // `error`), and a few stand for many of one kind.
    let mut unread = Bits::new(n);
    if kind.search {
        let at: Vec<usize> = (0..n)
            .filter(|&i| first[i] as usize == i && SEARCH_ERROR.is_match(&views[i]))
            .collect();
        let lines: Vec<Lead<'_>> = at
            .iter()
            .map(|&i| Lead::of(&views[i], views[i].rsplit(": ").next().unwrap_or("")))
            .collect();
        for (i, _) in at
            .into_iter()
            .zip(leads(&lines, limit / LEAD_SHARE))
            .filter(|&(_, led)| led)
        {
            unread.set(i);
        }
    }
    // What a capture left out is said wherever it is.
    if memchr::memmem::find(record.text.as_bytes(), b" left out here: ").is_some() {
        for i in (0..n).filter(|&i| crate::process::Gap::is_mark(&views[i])) {
            unread.set(i);
        }
    }
    for (i, &origin) in first.iter().enumerate() {
        for flags in [
            &mut strong,
            &mut weak,
            &mut zeros,
            &mut trivial,
            &mut phrases,
            &mut unread,
        ] {
            if flags.get(origin as usize) {
                flags.set(i);
            }
        }
    }
    // `test result:` announces an outcome, and this one is no diagnostic.
    for i in (0..n).filter(|&i| passed.get(i)) {
        strong.clear(i);
    }
    if let Some(roles) = &roles {
        for (i, &role) in roles.iter().enumerate() {
            if role != Diff::None {
                strong.clear(i);
                weak.clear(i);
                zeros.clear(i);
                trivial.clear(i);
                if matches!(role, Diff::Context | Diff::Hunk) {
                    trivial.set(i);
                }
            }
        }
    }
    // Every line of a lockfile or generated file's diff but its header is
    // hidden behind that header's summary; each stays a unit of its own, so
    // the view counts it as omitted.
    let sections = match (&roles, kind.diff_files) {
        (Some(roles), true) => diff_sections(&views, roles),
        _ => Vec::new(),
    };
    let mut collapsed = Bits::new(n);
    // Density orders the files of a plain `git diff` only: in `git log -p`
    // a commit's message must not queue behind its changes.
    let files_only = roles.as_ref().is_some_and(|roles| {
        sections.len() >= 2 && roles.iter().filter(|&&r| r == Diff::File).count() == sections.len()
    });
    let mut weights = vec![0u16; if files_only { n } else { 0 }];
    for section in &sections {
        if section.generated {
            collapsed.fill(section.header + 1..section.end);
        } else if files_only {
            weights[section.header..section.end].fill(section.density());
        }
    }
    for i in (0..n).filter(|&i| collapsed.get(i)) {
        trivial.clear(i);
    }
    if roles.is_some() {
        // The same text can be a hunk's context, a line hidden with a
        // lockfile's diff and a line of another command's output: these are
        // grouped apart, so each only repeats the lines read as it is.
        let mut by_text: HashMap<(&str, bool, bool), u32> = HashMap::default();
        for (i, view) in views.iter().enumerate() {
            let read_as = (view.as_ref(), trivial.get(i), collapsed.get(i));
            first[i] = *by_text.entry(read_as).or_insert(i as u32);
        }
    }
    // Collapsed sections by their header line, which each unit asks for: a
    // diff of thousands of files is not searched once per line.
    let generated: HashMap<usize, &DiffSection> = sections
        .iter()
        .filter(|s| s.generated)
        .map(|s| (s.header, s))
        .collect();
    // Context is the window around a diagnostic; head and tail lines only
    // count for priority.
    let mut context = Bits::new(n);
    let around = |i: usize| i.saturating_sub(3)..(i + 9).min(n);
    let explicit = (0..n).any(|i| strong.get(i) && !phrases.get(i));
    for i in (0..n).filter(|&i| strong.get(i) && !phrases.get(i)) {
        context.fill(around(i));
    }
    let mut nearby = Bits(context.0.clone());
    // What surrounds a phrase goes before ordinary lines only, and only
    // around a few of them.
    let few = (0..n).filter(|&i| phrases.get(i) && first[i] as usize == i);
    for i in few.take(FLOOD) {
        nearby.fill(around(i));
    }
    nearby.fill(0..n.min(3));
    nearby.fill(n.saturating_sub(5)..n);

    // Diagnostics group by their text without timestamps: their variable
    // parts (counters, ids) are evidence and stay visible. Other lines group
    // by template.
    let mut groups: Vec<Group> = Vec::new();
    let mut owner: Vec<u32> = vec![NONE; n];
    // The group of each first occurrence; repetitions look it up by index.
    let mut slot_of_first: Vec<u32> = vec![NONE; n];
    let mut by_template: HashMap<String, u32> = HashMap::default();
    let mut by_diagnostic: HashMap<String, u32> = HashMap::default();
    // One reusable buffer: a template key is only copied when it is new, so a
    // scan over many same-shaped lines allocates once, not once per line.
    let mut key = String::new();
    // The last line that is not trivial, when it is the first diagnostic of its
    // template: the location below it is the one to open, and stays apart from
    // those of a flood of warnings in the same file.
    let mut headline: Option<usize> = None;
    let mut headlines: HashSet<String> = HashSet::default();
    // The group of each such location, by the first line of its text: one that
    // a warning named before is not shown there instead.
    let mut located: HashMap<u32, u32> = HashMap::default();
    // A group of line `i` alone.
    let alone = |i: usize, zeros: bool| Group {
        first: i as u32,
        last: i as u32,
        count: 1,
        exact: true,
        context: context.get(i),
        nearby: nearby.get(i),
        rewritten: rewritten.binary_search(&(i as u32)).is_ok(),
        zeros,
    };
    fn join(groups: &mut Vec<Group>, first: &[u32], slot: u32, line: Group) {
        if slot as usize == groups.len() {
            groups.push(line);
        } else if groups[slot as usize].count == 0 {
            groups[slot as usize] = line;
        } else {
            let group = &mut groups[slot as usize];
            group.last = line.last;
            group.count += 1;
            group.exact &= first[group.first as usize] == first[line.first as usize];
            group.context |= line.context;
            group.nearby |= line.nearby;
            group.rewritten |= line.rewritten;
        }
    }
    // A few repetitions inside a diagnostic's context stay in source order;
    // massive repetition folds wherever it is. A few lines that count no
    // failure (`unreachable=2 failed=0` for one of five hosts) are all shown.
    let folds = |g: &Group| {
        g.count > 1
            && (!g.context || g.count as usize >= FOLD_IN_CONTEXT)
            && (!g.zeros || g.exact || g.count >= ZEROS_MIN_LINES)
    };
    for (i, view) in views.iter().enumerate() {
        if trivial.get(i) {
            continue;
        }
        // Identical text always shares a group, and identical text has an
        // identical template, so a repetition skips building one. On a log of
        // repeated lines that is every line after the first.
        let origin = first[i] as usize;
        let locates = headline.take().is_some_and(|h| i - h <= GLUE_REACH) && FRAME.is_match(view);
        if strong.get(i) && origin == i {
            clean::template_into(view, &mut key);
            if !seen.strong.contains(key.as_str()) && headlines.insert(key.clone()) {
                headline = Some(i);
            }
        }
        let slot = if collapsed.get(i) {
            // Shown nowhere: never the representative of other lines.
            groups.len() as u32
        } else if locates {
            // Nor does the location of a first diagnostic fold by template.
            let next = groups.len() as u32;
            let slot = *located.entry(origin as u32).or_insert(next);
            if slot_of_first[origin] == NONE {
                slot_of_first[origin] = slot;
            }
            slot
        } else if slot_of_first[origin] != NONE {
            slot_of_first[origin]
        } else if exact_only
            || results.get(i)
            || matches!(role(i), Diff::File | Diff::Change | Diff::Message)
        {
            // Headers, changes and commit messages are evidence: they never
            // fold by template, only with the very same text (a file every
            // commit touches). Nor does any line of a text that fits.
            slot_of_first[i] = groups.len() as u32;
            groups.len() as u32
        } else if strong.get(i) || weak.get(i) {
            // Repetitions of one diagnostic differ by their timestamps only.
            clean::diagnostic_key_into(view, &mut key);
            let slot = match by_diagnostic.get(key.as_str()) {
                Some(&slot) => slot,
                None => {
                    by_diagnostic.insert(key.clone(), groups.len() as u32);
                    groups.len() as u32
                }
            };
            slot_of_first[i] = slot;
            slot
        } else {
            clean::template_into(view, &mut key);
            if zeros.get(i) {
                // `0 failed, 0 timed out` does not speak for `0 failed, 7 timed
                // out`: which counts are none is part of the shape.
                zero_counts_into(view, &mut key);
            }
            let slot = match by_template.get(key.as_str()) {
                Some(&slot) => slot,
                None => {
                    by_template.insert(key.clone(), groups.len() as u32);
                    groups.len() as u32
                }
            };
            slot_of_first[i] = slot;
            slot
        };
        join(&mut groups, &first, slot, alone(i, zeros.get(i)));
        owner[i] = slot;
    }
    drop(by_diagnostic);
    // Lines with a rare number leave their template's group, one group per
    // value: folded with the rest, the line shown would speak for them.
    let odd = odd_numbers(
        &views,
        &first,
        &owner,
        by_template.into_values().filter_map(|slot| {
            let group = &groups[slot as usize];
            (!group.exact && group.count >= ODD_MIN_LINES && folds(group))
                .then_some((slot, group.count))
        }),
        limit / LEAD_SHARE,
    );
    let odd_from = groups.len() as u32;
    if !odd.is_empty() {
        for &slot in odd.keys() {
            groups[slot as usize].count = 0;
        }
        let mut slots: HashMap<(u32, usize), u32> = HashMap::default();
        let mut numbers = Vec::new();
        for i in 0..n {
            let Some(rare) = odd.get(&owner[i]) else {
                continue;
            };
            let origin = first[i] as usize;
            let slot = if origin != i {
                slot_of_first[origin]
            } else {
                clean::numbers_into(&views[i], &mut key, &mut numbers);
                let found = rare.iter().position(|(place, value)| {
                    let number = numbers.get(*place).copied().flatten();
                    number.is_some_and(|(start, end)| {
                        views[i][start as usize..end as usize] == **value
                    })
                });
                let next = groups.len() as u32;
                found.map_or(owner[i], |at| *slots.entry((owner[i], at)).or_insert(next))
            };
            slot_of_first[i] = slot;
            join(
                &mut groups,
                &first,
                slot,
                alone(i, zeros.get(i) && slot < odd_from),
            );
            owner[i] = slot;
        }
    }
    let odd_slots = odd_from..groups.len() as u32;
    // A nontrivial line is shown in place unless it folds into an earlier
    // occurrence. A trivial line next to one (ignoring other trivial lines)
    // is glued: it stays where it is. One between lines shown elsewhere has
    // nothing to hold together and folds by exact text, as any other line.
    let in_place = |i: usize| {
        let group = &groups[owner[i] as usize];
        !folds(group) || group.first as usize == i
    };
    // In a diff, a file header ends what can glue and its metadata lines are
    // transparent, so a hunk glues to its own changes only.
    let mut glued = Bits::new(n);
    for order in [true, false] {
        let lines: Box<dyn Iterator<Item = usize>> = if order {
            Box::new(0..n)
        } else {
            Box::new((0..n).rev())
        };
        // Lines since the last nontrivial line shown in place, if any.
        let mut reach: Option<usize> = None;
        for i in lines {
            match role(i) {
                Diff::File => reach = None,
                Diff::Meta => {}
                _ if !trivial.get(i) => reach = in_place(i).then_some(0),
                _ => {
                    reach = reach.map(|r| r + 1);
                    // A hunk header locates the first change below it, past
                    // however much context Git shows before that change.
                    let locates = !order && role(i) == Diff::Hunk;
                    if reach.is_some_and(|r| locates || r <= GLUE_REACH) {
                        glued.set(i);
                    }
                }
            }
        }
    }
    for i in 0..n {
        if !trivial.get(i) {
            continue;
        }
        let origin = first[i] as usize;
        let slot = if glued.get(i) {
            // Only a contiguous run of the same glued text folds.
            if i > 0 && glued.get(i - 1) && first[i - 1] == first[i] {
                owner[i - 1]
            } else {
                groups.len() as u32
            }
        } else if slot_of_first[origin] != NONE {
            slot_of_first[origin]
        } else {
            slot_of_first[origin] = groups.len() as u32;
            groups.len() as u32
        };
        join(&mut groups, &first, slot, alone(i, false));
        owner[i] = slot;
    }
    drop(slot_of_first);
    let folds: Vec<bool> = groups.iter().map(folds).collect();
    let folded: usize = groups
        .iter()
        .zip(&folds)
        .filter(|(_, folds)| **folds)
        .map(|(g, _)| g.count as usize)
        .sum();
    let mostly_folded = n >= FOLD_MAJORITY_MIN_LINES && folded * 10 >= n * FOLD_MAJORITY_TENTHS;
    // The files of each group of similar matches: `x1.ts` and `x2.ts` share a
    // template, and each has its own matches.
    let mut matches: HashMap<u32, Vec<(String, usize)>> = HashMap::default();
    if kind.search {
        for i in (0..n).filter(|&i| folds[owner[i] as usize] && !groups[owner[i] as usize].exact) {
            let Some((path, true)) = search_line(&views[i], |_| false) else {
                continue;
            };
            let files = matches.entry(owner[i]).or_default();
            // A search lists a file's matches together.
            match files.last_mut().filter(|(last, _)| last == path) {
                Some((_, count)) => *count += 1,
                None => files.push((path.to_owned(), 1)),
            }
        }
    }
    let base = record.start_line.unwrap_or(1);
    // Source lines are only needed to measure a line that is cut, and units
    // are emitted in increasing line order, so one forward cursor serves all.
    let mut raw_lines = record.text.split_inclusive('\n');
    let mut raw_at = 0;
    // The priority of the unit showing each nontrivial line in place, so a
    // glued unit can take its neighbours' once every unit is known. A line
    // folded into an earlier occurrence is `AWAY`: nothing glues to it.
    const TRIVIAL: u8 = u8::MAX;
    const AWAY: u8 = u8::MAX - 1;
    let mut line_priority: Vec<u8> = (0..n)
        .map(|i| if trivial.get(i) { TRIVIAL } else { AWAY })
        .collect();
    // (unit index, first line, last line) of each glued unit.
    let mut trivial_units: Vec<(usize, usize, usize)> = Vec::new();
    // (unit index, first line, last line) of each unit a hint ranks up.
    let mut hinted: Vec<(usize, usize, usize)> = Vec::new();
    // Lines shown in place as the first diagnostic of their template: the
    // frame right below one ranks with it.
    let mut first_diagnostic = Bits::new(n);
    let bare = kind.bare;
    let mut i = 0;
    while i < n {
        let slot = owner[i] as usize;
        let group = &groups[slot];
        let overwritten = |i: usize| rewritten.binary_search(&(i as u32)).is_ok();
        let (first_line, last, count, exact, near, rewritten) = if folds[slot] {
            if group.first as usize != i {
                i += 1;
                continue;
            }
            (
                i,
                group.last as usize,
                group.count as usize,
                group.exact,
                group.nearby,
                group.rewritten,
            )
        } else {
            // Unfolded members still merge with contiguous identical lines.
            let mut j = i;
            while j + 1 < n && owner[j + 1] as usize == slot && first[j + 1] == first[i] {
                j += 1;
            }
            let rewritten = (i..=j).any(overwritten);
            (i, j, j + 1 - i, true, nearby.any(i..=j), rewritten)
        };
        let odd = odd_slots.contains(&(slot as u32)) && !reading && !kind.install;
        let priority = if first_line == 0 || last + 1 == n || unread.get(i) {
            4
        } else if results.get(i) {
            if passed.get(i) { 1 } else { 3 }
        } else if role(i) == Diff::File {
            2
        } else if matches!(role(i), Diff::Change | Diff::Message) {
            // A distinct change or commit message is the evidence; one
            // repeated across files or commits is mechanical and ranks below
            // the headers that list them.
            if count == 1 { 2 } else { 1 }
        } else if role(i) == Diff::Meta {
            0
        } else if glued.get(i) {
            trivial_units.push((units.len(), first_line, last));
            TRIVIAL
        } else if phrases.get(i) && strong.get(i) {
            // The first of its template: after an explicit error and what
            // surrounds it, first of all when there is none.
            let new = first_of_template(&mut seen.strong, &views[i], &mut key);
            if new {
                first_diagnostic.set(i);
            }
            match (new, explicit) {
                (_, true) if context.get(i) => 2,
                (false, _) => 1,
                (true, true) => 2,
                (true, false) => 3,
            }
        } else if strong.get(i) {
            // The first diagnostic of each template, then its variants.
            if first_of_template(&mut seen.strong, &views[i], &mut key) {
                first_diagnostic.set(i);
                3
            } else {
                2
            }
        } else if weak.get(i) {
            if first_of_template(&mut seen.weak, &views[i], &mut key) {
                2
            } else {
                1
            }
        } else if zeros.get(i)
            && (folds[slot] || group.zeros)
            && !(odd_slots.contains(&(slot as u32)) && !context.get(first_line))
        {
            // The summary of a run that went well, behind what went wrong.
            2
        } else if !folds[slot]
            && FRAME.is_match(&views[i])
            && (i.saturating_sub(GLUE_REACH)..i)
                .rev()
                .find(|&j| !trivial.get(j))
                .is_some_and(|j| first_diagnostic.get(j))
        {
            // Where the failure above happened: shown with it, not lost
            // among the locations of a flood of warnings.
            3
        } else if odd && !context.get(first_line) {
            // The rare number among similar lines is what the reader is after,
            // once a failure has its detail.
            1
        } else if group.count == 1 && mostly_folded && !trivial.get(i) {
            // The rare line among folded noise is what the reader is after.
            2
        } else if context.get(first_line) || FRAME.is_match(&views[i]) {
            // A failure's own detail outranks the head and tail padding, which
            // would otherwise fill the budget and leave only its first line.
            2
        } else if near {
            1
        } else if !reading && !kind.search && !kind.install && HINT.is_match(&views[i]) {
            hinted.push((units.len(), first_line, last));
            1
        } else {
            0
        };
        let (a, b) = (base + first_line, base + last);
        let label = if count == 1 {
            Label::Line(a)
        } else if exact && last + 1 - first_line == count {
            Label::Run { a, b, n: count }
        } else if exact {
            Label::Repeat { a, n: count, b }
        } else {
            Label::Similar { a, n: count, b }
        };
        // Each line's view is displayed at most once: move it into its unit.
        let view = std::mem::take(&mut views[i]);
        let raw = || {
            let line = raw_lines.nth(i - raw_at).unwrap();
            raw_at = i + 1;
            line
        };
        let mut unit = Unit::text(record, label, view, raw, priority, limit, bare);
        unit.rewritten = rewritten;
        if kind.search && matches!(unit.label, Label::Similar { .. }) {
            unit.matches = matches.remove(&(slot as u32)).unwrap_or_default();
        }
        unit.anchored = odd;
        unit.passed = passed.get(i);
        unit.phrase = strong.get(i) && phrases.get(i) && !context.get(i);
        if let Some(section) = generated.get(&i) {
            let mut label = String::new();
            let (mut added, mut removed) = (section.added, section.removed);
            if count == 1 {
                Label::Line(a).write(&record.source, bare, &mut label);
                label.push_str(&format!("-{}", base + section.end - 1));
            } else {
                // Its header folded: the commits that changed the file share
                // one line, which counts what they all changed.
                (added, removed) = (first_line..=last)
                    .filter(|&k| owner[k] as usize == slot)
                    .filter_map(|k| generated.get(&k))
                    .fold((0, 0), |(a, r), s| (a + s.added, r + s.removed));
                unit.label.write(&record.source, bare, &mut label);
            }
            label.push_str(&format!(
                " file={} changed=+{added}/-{removed} omitted",
                section.path
            ));
            unit = Unit::summary(record, label, priority);
        } else if kind.install && INSTALL_SUMMARY.is_match(unit.line.as_deref().unwrap_or("")) {
            // What was installed is the outcome, whatever its position.
            unit.priority = unit.priority.max(3);
        } else if collapsed.get(i) || (kind.install && unit.priority == 0) {
            unit.priority = CAPPED;
        } else if priority != TRIVIAL {
            if count == 1 && later.get(i) && !unread.get(i) {
                // What a match says does not take the room of the first ones
                // of other files: a search for `error` finds nothing else.
                unit.priority = u8::from(unit.priority >= 2);
            } else if count == 1 && first_matches.get(i) {
                unit.priority = unit.priority.max(1);
                unit.listed = true;
            }
            anchoring.promote(&mut unit);
        }
        if let Some(&weight) = weights.get(i) {
            unit.weight = weight;
        }
        let priority = unit.priority;
        units.push(unit);
        if collapsed.get(i) {
            // Nothing glues to a hidden line.
        } else if role(i) == Diff::File {
            // A file header ends the previous hunk: nothing glues across it.
        } else if role(i) == Diff::Meta {
            line_priority[i] = TRIVIAL;
        } else if !trivial.get(i) {
            let shown = if folds[slot] { i..=i } else { i..=last };
            line_priority[shown].fill(priority);
        }
        i = if folds[slot] { i + 1 } else { last + 1 };
    }
    // Many hints of one kind are a flood as well: the others are ordinary.
    let lines: Vec<Lead<'_>> = hinted
        .iter()
        .map(|&(unit, ..)| {
            let line = units[unit].line.as_deref().unwrap_or("");
            Lead::of(line, HINT.find(line).map_or("", |m| m.as_str()))
        })
        .collect();
    for ((unit, first_line, last), led) in hinted
        .iter()
        .copied()
        .zip(leads(&lines, limit / LEAD_SHARE))
    {
        if !led && units[unit].priority == 1 {
            units[unit].priority = 0;
            for shown in &mut line_priority[first_line..=last] {
                *shown = if *shown == 1 { 0 } else { *shown };
            }
        }
    }
    // A glued unit ranks with the lower of its neighbours shown in place: it
    // is shown when both lines it separates are, so retained code keeps its
    // braces and blank lines and reads as one block.
    // Each carry is the priority and line of the nearest such neighbour; one
    // further than GLUE_REACH lines away does not count.
    let carried = |carry: &mut Option<(u8, usize)>, priority: u8, line: usize| match priority {
        TRIVIAL => {}
        AWAY => *carry = None,
        priority => *carry = Some((priority, line)),
    };
    let mut before = vec![None; trivial_units.len()];
    let (mut k, mut carry) = (0, None);
    for (line, &priority) in line_priority.iter().enumerate() {
        while k < trivial_units.len() && trivial_units[k].1 == line {
            before[k] = carry
                .filter(|&(_, at)| line - at <= GLUE_REACH)
                .map(|(p, _)| p);
            k += 1;
        }
        carried(&mut carry, priority, line);
    }
    let (mut k, mut carry) = (trivial_units.len(), None);
    for (line, &priority) in line_priority.iter().enumerate().rev() {
        while k > 0 && trivial_units[k - 1].2 == line {
            k -= 1;
            let (unit, first_line, _) = trivial_units[k];
            // A hunk header ranks with the change it locates, at any distance.
            if role(first_line) == Diff::Hunk
                && let Some((priority, _)) = carry
            {
                units[unit].priority = priority;
                continue;
            }
            let after = carry
                .filter(|&(_, at)| at - line <= GLUE_REACH)
                .map(|(p, _)| p);
            units[unit].priority = match (before[k], after) {
                (Some(a), Some(b)) => a.min(b),
                (Some(p), None) | (None, Some(p)) => p,
                (None, None) => 0,
            };
        }
        carried(&mut carry, priority, line);
    }
}

/// How an output is read: as a file (no diagnostic ranking), as search
/// results grouped by file, and so on. Explicit queries keep the default.
#[derive(Clone, Copy, Default)]
struct Kind {
    file_read: bool,
    search: bool,
    /// Diffs: lockfiles and generated files collapse to one counted line and
    /// real files rank by change density.
    diff_files: bool,
    /// A package install: only diagnostics, their context and the first and
    /// last lines are shown, never ordinary progress.
    install: bool,
    /// Lines that differ only by their numbers fold together only when the
    /// text does not fit; one that fits folds identical lines only.
    similar_on_overflow: bool,
    /// Test runs: cargo's per-binary `test result:` lines are shown before
    /// ordinary lines, after what failed, and never fold by template.
    tests: bool,
    /// A view whose every record is the one `input` text writes its labels
    /// without `input:` (`view` decides; text units are measured so).
    bare: bool,
}

impl Kind {
    fn of(profile: Option<crate::commands::Profile>) -> Self {
        use crate::commands::Profile;
        Self {
            file_read: profile == Some(Profile::FileRead),
            search: profile == Some(Profile::Search),
            diff_files: true,
            install: profile == Some(Profile::Install),
            similar_on_overflow: true,
            tests: profile == Some(Profile::Tests),
            bare: true,
        }
    }
}

/// The closing summary of a package install: what it installed or found
/// up to date (npm, pnpm, yarn, bun, pip, uv, bundler, Homebrew).
static INSTALL_SUMMARY: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"(?i-u:^\s*(added|removed|changed|up to date|audited) [0-9]+ packages?|^\s*Successfully installed |^\s*(Installed|Uninstalled|Resolved|Prepared|Audited) [0-9]+ packages? in |^\s*Bundle complete|^\s*Done in [0-9.]+m?s|^\s*Packages: [+-][0-9]+|^\s*Already up[- ]to[- ]date|^==> Summary|^\s*Requirement already satisfied)").unwrap()
});

/// Entries above which a listed directory is folded to a summary.
const LISTING_DIRECTORY: usize = 8;
/// Extensions a folded directory's summary names; the rest are counted.
const LISTING_EXTENSIONS: usize = 4;

/// One line of a path listing: its directory and name, or a line that is
/// not an entry (a `find:` error, `ls -R`'s blank lines, `tree`'s total).
struct ListingLine {
    directory: Option<String>,
    name: String,
}

/// Parse `find`/`git ls-files` (a path per line), `ls -R` (`dir:` headers
/// then names) or `tree` (`├── name` with four columns per level). None when
/// the text is none of them, or a search result (`path:N:`, or `path:text`
/// from a search without line numbers).
fn parse_listing(views: &[Cow<'_, str>]) -> Option<Vec<ListingLine>> {
    let nonblank: Vec<&str> = views
        .iter()
        .map(|v| v.as_ref())
        .filter(|v| !v.trim().is_empty())
        .collect();
    if nonblank.len() < 2 || nonblank.iter().any(|v| search_line(v, |_| false).is_some()) {
        return None;
    }
    let tree = nonblank.iter().filter(|v| v.contains("── ")).count() * 2 >= nonblank.len();
    let ls =
        nonblank[0].ends_with(':') && nonblank.iter().filter(|v| v.ends_with(':')).count() >= 2;
    let paths = nonblank
        .iter()
        .all(|v| !v.starts_with(char::is_whitespace) && !v.contains('\t'))
        && nonblank.iter().filter(|v| v.contains(':')).count() * 2 < nonblank.len()
        && nonblank.iter().filter(|v| v.contains('/')).count() * 2 >= nonblank.len();
    let other = |name: &str| ListingLine {
        directory: None,
        name: name.to_owned(),
    };
    let entry = |directory: &str, name: &str| ListingLine {
        directory: Some(directory.to_owned()),
        name: name.to_owned(),
    };
    if tree {
        // The directory of each depth, from `tree`'s indentation.
        let mut stack: Vec<String> = vec![String::new()];
        return Some(
            views
                .iter()
                .map(|view| {
                    let Some(at) = view.find("── ") else {
                        return other(view);
                    };
                    let depth = view[..at].chars().count() / 4;
                    let name = &view[at + "── ".len()..];
                    stack.truncate(depth + 1);
                    let directory = stack.last().cloned().unwrap_or_default();
                    stack.push(format!("{directory}{name}/"));
                    entry(&directory, name)
                })
                .collect(),
        );
    }
    if ls {
        let mut directory: Option<String> = None;
        return Some(
            views
                .iter()
                .map(|view| {
                    if let Some(header) = view.strip_suffix(':') {
                        directory = Some(format!("{}/", header.trim_end_matches('/')));
                        return other(view);
                    }
                    match &directory {
                        Some(d)
                            if !view.trim().is_empty()
                                && !view.starts_with("total ")
                                && !SEARCH_ERROR.is_match(view) =>
                        {
                            entry(d, view)
                        }
                        _ => other(view),
                    }
                })
                .collect(),
        );
    }
    if paths {
        return Some(
            views
                .iter()
                .map(|view| {
                    if view.trim().is_empty() || view.contains(": ") {
                        return other(view);
                    }
                    let path = view.trim_end_matches('/');
                    match path.rsplit_once('/') {
                        Some((directory, name)) => entry(&format!("{directory}/"), name),
                        None => entry("", path),
                    }
                })
                .collect(),
        );
    }
    None
}

/// The extension a listing summary counts a name under.
fn extension(name: &str) -> &str {
    match name.rsplit_once('.') {
        Some((stem, ext))
            if !stem.is_empty() && !ext.is_empty() && ext.len() <= 8 && !ext.contains('/') =>
        {
            ext
        }
        _ => "none",
    }
}

/// A listing too long to show whole: a directory of more than
/// `LISTING_DIRECTORY` entries is summarized as `DIR/ files=N ext=E:n,...`
/// before its first entry, and only its first and last entries are shown.
/// Lines are labeled as everywhere else (`source:a`, or `source:a-b` range
/// blocks; without `source:` when `bare`). Returns (body, shown lines,
/// omitted lines), or None when the text is not a listing or no directory
/// folds.
fn listing_view(record: &Record, available: usize, bare: bool) -> Option<(String, usize, usize)> {
    let views: Vec<Cow<'_, str>> = record
        .text
        .split_inclusive('\n')
        .map(clean::line_view)
        .collect();
    let lines = parse_listing(&views)?;
    let mut hidden = Bits::new(lines.len());
    let mut entries: HashMap<&str, Vec<usize>> = HashMap::default();
    for (i, line) in lines.iter().enumerate() {
        if let Some(directory) = &line.directory {
            entries.entry(directory.as_str()).or_default().push(i);
        }
    }
    let mut summary: HashMap<usize, String> = HashMap::default();
    for (directory, members) in &entries {
        if members.len() <= LISTING_DIRECTORY {
            continue;
        }
        let mut counts: HashMap<&str, usize> = HashMap::default();
        for &i in members {
            *counts.entry(extension(&lines[i].name)).or_default() += 1;
        }
        let mut counts: Vec<(&str, usize)> = counts.into_iter().collect();
        counts.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
        let mut ext: Vec<String> = counts
            .iter()
            .take(LISTING_EXTENSIONS)
            .map(|(e, n)| format!("{e}:{n}"))
            .collect();
        if counts.len() > LISTING_EXTENSIONS {
            ext.push(format!("+{}", counts.len() - LISTING_EXTENSIONS));
        }
        let shown = if directory.is_empty() { "." } else { directory };
        summary.insert(
            members[0],
            format!("{shown} files={} ext={}\n", members.len(), ext.join(",")),
        );
        for &i in &members[1..members.len() - 1] {
            hidden.set(i);
        }
    }
    if summary.is_empty() {
        return None;
    }
    // Shown lines in order, cut where the budget ends: a summary always
    // travels with the entry it precedes.
    let base = record.start_line.unwrap_or(1);
    let source = if bare {
        String::new()
    } else {
        format!("{}:", record.source)
    };
    let n = lines.len();
    let fits = |available: usize| fill_listing(&views, &hidden, &summary, &source, base, available);
    let (mut body, mut shown, cut) = fits(available);
    if cut < n {
        // What the search could not read and what it ends with are said behind
        // the cut, in a quarter of the view at most: without them a listing
        // looks whole. The last line comes first in line for that room.
        let label = |i: usize| {
            format!(
                "{source}{} {}\n",
                base + i,
                views[i].trim_end_matches(['\n', '\r'])
            )
        };
        let last = (0..n).rev().find(|&i| !views[i].trim().is_empty());
        let errors: Vec<usize> = (0..n)
            .filter(|&i| {
                !hidden.get(i)
                    && (SEARCH_ERROR.is_match(&views[i]) || crate::process::Gap::is_mark(&views[i]))
            })
            .collect();
        // Those behind `cut` that fit `room`, in order.
        let closing = |cut: usize, mut room: usize| {
            let mut closing: Vec<(usize, String)> = Vec::new();
            let others = errors.iter().copied().filter(|&i| Some(i) != last);
            for i in last.into_iter().chain(others).filter(|&i| i >= cut) {
                let line = label(i);
                if line.len() <= room {
                    room -= line.len();
                    closing.push((i, line));
                }
            }
            closing.sort_unstable_by_key(|&(i, _)| i);
            closing
        };
        // An error the listing itself reaches takes none of that room.
        let quarter = available / 4;
        let reserved: usize = closing(fits(available - quarter).2, quarter)
            .iter()
            .map(|(_, line)| line.len())
            .sum();
        let cut;
        (body, shown, cut) = fits(available - reserved);
        for (_, line) in closing(cut, available - body.len()) {
            body.push_str(&line);
            shown += 1;
        }
    }
    (!body.is_empty()).then(|| (body, shown, n - shown))
}

/// The lines of a listing that are not `hidden`, in order, cut where
/// `available` ends: the text, how many of its lines it shows and the first
/// one it does not reach.
fn fill_listing(
    views: &[Cow<'_, str>],
    hidden: &Bits,
    summary: &HashMap<usize, String>,
    source: &str,
    base: usize,
    available: usize,
) -> (String, usize, usize) {
    use std::fmt::Write;
    let mut body = String::new();
    let (mut shown, mut i) = (0, 0);
    let n = views.len();
    while i < n {
        if hidden.get(i) {
            i += 1;
            continue;
        }
        let mut j = i;
        while j + 1 < n && !hidden.get(j + 1) && !summary.contains_key(&(j + 1)) {
            j += 1;
        }
        let text = |k: usize| views[k].trim_end_matches(['\n', '\r']);
        let render = |end: usize| {
            let mut part = summary.get(&i).cloned().unwrap_or_default();
            if end + 1 - i >= BLOCK_MIN_LINES {
                let _ = writeln!(part, "{source}{}-{}", base + i, base + end);
                for k in i..=end {
                    let _ = writeln!(part, " {}", text(k));
                }
            } else {
                for k in i..=end {
                    let _ = writeln!(part, "{source}{} {}", base + k, text(k));
                }
            }
            part
        };
        let mut part = render(j);
        if body.len() + part.len() > available {
            // Keep the longest beginning of this run that fits, then stop.
            let room = available - body.len();
            let mut end = i;
            let mut size =
                summary.get(&i).map_or(0, String::len) + source.len() + 2 * digits(base + j) + 2;
            while end <= j && size + text(end).len() + 2 <= room {
                size += text(end).len() + 2;
                end += 1;
            }
            if end == i {
                break;
            }
            part = render(end - 1);
            if body.len() + part.len() > available {
                break;
            }
            body.push_str(&part);
            shown += end - i;
            i = end;
            break;
        }
        body.push_str(&part);
        shown += j + 1 - i;
        i = j + 1;
    }
    (body, shown, i)
}

/// Matches of one file a search shows before other files' later
/// ones: its first and last, then those containing an anchor, then the
/// earliest.
const SEARCH_MATCHES: usize = 5;
/// Priority of a unit never selected: a line hidden behind a summary (a
/// lockfile's diff) or an install's ordinary progress.
const CAPPED: u8 = 9;

/// Longest path looked for before a context line's number, and how many of
/// its `-N-` may be part of the path.
const PATH_LONGEST: usize = 4096;
const PATH_NUMBERS: usize = 8;

static SEARCH_MATCH: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"^([^\s:][^:]*?):([0-9]+):").unwrap());
/// A time of day at the end of what `SEARCH_MATCH` takes for `path:N:`, with
/// its seconds after it: a log line, or the context line `path-N-` shows one on.
static SEARCH_CLOCK: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"^(?:|.*[^0-9A-Za-z_/.-]|.*[0-9]T|.*-[0-9]+-)[0-2][0-9]:[0-5][0-9]:$")
        .unwrap()
});

/// The path of a `path:N:text` match or a `path-N-text` context line of
/// `grep -n`/`rg -n` output, and whether it is a match. A context line's path
/// is one that `known` tells a match of this search has: a date
/// (`2026-12-01`) reads as line 12 of `2026` too.
fn search_line(view: &str, known: impl Fn(&str) -> bool) -> Option<(&str, bool)> {
    if let Some(c) = SEARCH_MATCH.captures(view) {
        let seconds = view.as_bytes()[c[0].len()..].first_chunk::<2>();
        let clock = seconds.is_some_and(|s| s.iter().all(u8::is_ascii_digit))
            && SEARCH_CLOCK.is_match(&c[0]);
        if !clock {
            return Some((c.get(1)?.as_str(), true));
        }
    }
    if view.starts_with(char::is_whitespace) {
        return None;
    }
    // Where a path can end. Its own digits (a date) come first; a line of
    // digits and dashes is not tried at every one.
    view.match_indices('-')
        .map(|(i, _)| i)
        .take_while(|&i| i <= PATH_LONGEST)
        .filter(|&i| {
            let rest = view[i + 1..].trim_start_matches(|c: char| c.is_ascii_digit());
            i > 0 && rest.starts_with('-') && view.len() - rest.len() > i + 1
        })
        .take(PATH_NUMBERS)
        .find_map(|i| known(&view[..i]).then_some((&view[..i], false)))
}

/// Match lines per file of every text record.
fn search_totals(data: &Dataset) -> HashMap<String, usize> {
    let mut totals: HashMap<String, usize> = HashMap::default();
    for record in data.records.iter().filter(|r| r.value.is_none()) {
        for line in record.text.split_inclusive('\n') {
            if let Some((path, true)) = search_line(&clean::line_view(line), |_| false) {
                *totals.entry(path.to_owned()).or_default() += 1;
            }
        }
    }
    totals
}

/// What a search says of itself in the middle of its results: a place it could
/// not read, so matches may be missing.
static SEARCH_ERROR: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"^(?:[^ :]*/)?(?:[efz]?grep|rg|ugrep|ag|ack|fd|find|ls|tree|git): [^ ]")
        .unwrap()
});

/// The lines of a search shown first, and the others: each file's first and
/// last match, its anchored matches and then its earliest, up to
/// `SEARCH_MATCHES`, with the context lines of their runs (contiguous lines
/// of the same file). The other matches, and context whose run holds only
/// such matches, are shown only with budget to spare. Returns (later, first).
fn search_ranks(views: &[Cow<'_, str>], anchoring: &Anchoring<'_>) -> (Bits, Bits) {
    let n = views.len();
    let mut lines: Vec<Option<(&str, bool)>> =
        views.iter().map(|v| search_line(v, |_| false)).collect();
    let mut capped = Bits::new(n);
    let mut by_path: HashMap<&str, Vec<usize>> = HashMap::default();
    for (i, line) in lines.iter().enumerate() {
        if let Some((path, true)) = line {
            by_path.entry(path).or_default().push(i);
        }
    }
    for (line, view) in lines.iter_mut().zip(views) {
        if line.is_none() {
            *line = search_line(view, |path| by_path.contains_key(path));
        }
    }
    for matches in by_path.values().filter(|m| m.len() > SEARCH_MATCHES) {
        let mut keep = vec![matches[0], matches[matches.len() - 1]];
        let anchored = matches.iter().filter(|&&i| anchoring.matches(&views[i]));
        for &i in anchored.chain(matches.iter()) {
            if keep.len() == SEARCH_MATCHES {
                break;
            }
            if !keep.contains(&i) {
                keep.push(i);
            }
        }
        for &i in matches {
            if !keep.contains(&i) {
                capped.set(i);
            }
        }
    }
    // Runs of contiguous lines naming the same file: context is kept with
    // any shown match of its run.
    let mut first = Bits::new(n);
    let mut start = 0;
    while start < n {
        let Some((path, _)) = lines[start] else {
            start += 1;
            continue;
        };
        let mut end = start + 1;
        while end < n && lines[end].is_some_and(|(p, _)| p == path) {
            end += 1;
        }
        let matched = (start..end).any(|i| lines[i].is_some_and(|(_, m)| m));
        let shown = (start..end).any(|i| lines[i].is_some_and(|(_, m)| m) && !capped.get(i));
        if matched && !shown {
            capped.fill(start..end);
        } else if matched {
            for i in (start..end).filter(|&i| !capped.get(i)) {
                first.set(i);
            }
        }
        start = end;
    }
    (capped, first)
}

/// The role of a line inside a unified diff.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Diff {
    /// Not part of a diff: ranked by the ordinary rules.
    None,
    /// `diff --git`, `---`/`+++` of a diff without one, or `commit <hash>`.
    File,
    /// `index`, mode, rename and the `---`/`+++` a `diff --git` already names.
    Meta,
    /// `@@ -a,b +c,d @@`.
    Hunk,
    /// An added or removed line.
    Change,
    /// Unchanged context inside a hunk.
    Context,
    /// A commit message line of `git log -p`.
    Message,
}

/// Classify every line of a record that contains a unified diff (`diff
/// --git`, or `---` then `+++` then `@@`); None when it contains none.
fn diff_roles(views: &[Cow<'_, str>]) -> Option<Vec<Diff>> {
    let starts = |i: usize, prefix: &str| views.get(i).is_some_and(|v| v.starts_with(prefix));
    let plain = |i: usize| starts(i, "--- ") && starts(i + 1, "+++ ") && starts(i + 2, "@@ ");
    if !(0..views.len()).any(|i| starts(i, "diff --git ") || plain(i)) {
        return None;
    }
    #[derive(PartialEq)]
    enum State {
        Outside,
        /// After `git log`'s `commit <hash>`, before the first diff.
        Commit,
        Header,
        Hunk,
    }
    let commit = |view: &str| {
        view.strip_prefix("commit ").is_some_and(|rest| {
            let hash = rest.split(' ').next().unwrap_or("");
            hash.len() >= 7 && hash.bytes().all(|b| b.is_ascii_hexdigit())
        })
    };
    let mut state = State::Outside;
    // Lines the current hunk's header still announces, old and new side.
    let mut left = (usize::MAX, usize::MAX);
    let mut roles = vec![Diff::None; views.len()];
    // The current hunk's header, and whether its file is a lockfile.
    let (mut hunk, mut generated) = (0, false);
    let mut i = 0;
    while i < views.len() {
        let view = views[i].as_ref();
        let unmet = state == State::Hunk && left != (0, 0) && left.0 != usize::MAX;
        roles[i] = if view.starts_with("diff --git ") {
            state = State::Header;
            generated = view.rsplit(" b/").next().is_some_and(generated_file);
            Diff::File
        } else if commit(view) {
            state = State::Commit;
            Diff::File
        } else if state == State::Commit && view.starts_with("    ") {
            Diff::Message
        } else if state == State::Commit
            && (view.is_empty()
                || [
                    "Author:",
                    "AuthorDate:",
                    "Commit:",
                    "CommitDate:",
                    "Date:",
                    "Merge:",
                ]
                .iter()
                .any(|p| view.starts_with(p)))
        {
            Diff::Meta
        } else if state == State::Outside && plain(i) {
            roles[i + 1] = Diff::File;
            state = State::Header;
            generated = false;
            i += 1;
            Diff::File
        } else if state != State::Outside && view.starts_with("@@ ") {
            state = State::Hunk;
            hunk = i;
            left = hunk_lines(view).unwrap_or((usize::MAX, usize::MAX));
            Diff::Hunk
        } else if state == State::Header
            && [
                "index ",
                "--- ",
                "+++ ",
                "new file mode",
                "deleted file mode",
                "old mode",
                "new mode",
                "similarity index",
                "dissimilarity index",
                "rename from",
                "rename to",
                "copy from",
                "copy to",
                "Binary files",
            ]
            .iter()
            .any(|p| view.starts_with(p))
        {
            Diff::Meta
        } else if state == State::Hunk && left.1 > 0 && view.starts_with('+') {
            left.1 -= 1;
            Diff::Change
        } else if state == State::Hunk && left.0 > 0 && view.starts_with('-') {
            left.0 -= 1;
            Diff::Change
        } else if state == State::Hunk
            && (view.is_empty()
                || view.starts_with('\\')
                || (view.starts_with(' ') && left.0 > 0 && left.1 > 0))
        {
            // A blank line may also separate a finished hunk from the next
            // commit; an indented one after it is another program's output.
            if !view.starts_with('\\') {
                left = (left.0.saturating_sub(1), left.1.saturating_sub(1));
            }
            Diff::Context
        } else {
            if unmet {
                end_cut_hunk(views, &mut roles[..i], hunk, generated);
            }
            state = State::Outside;
            Diff::None
        };
        i += 1;
    }
    if state == State::Hunk && left != (0, 0) && left.0 != usize::MAX {
        end_cut_hunk(views, &mut roles, hunk, generated);
    }
    Some(roles)
}

/// End a hunk that holds fewer lines than its header announces: the diff was
/// cut (`git diff | head`), and lines of the next command's output that are
/// indented, or start with a sign, were read as its context and changes. It
/// ends before a line that reports a failure, and after its last change
/// with three lines of context. A lockfile's context is hidden with it, so
/// there more than three lines are none.
fn end_cut_hunk(views: &[Cow<'_, str>], roles: &mut [Diff], hunk: usize, generated: bool) {
    let reports = |i: usize| {
        let said = views[i].trim_start();
        FAILURE_REPORT.is_match(said)
            || said.starts_with(['×', '✕', '✗', '✖'])
            || said.contains("' panicked at ")
    };
    let end = (hunk + 1..roles.len())
        .find(|&i| reports(i))
        .unwrap_or(roles.len());
    let changed = (hunk + 1..end)
        .rfind(|&i| roles[i] == Diff::Change)
        .unwrap_or(hunk);
    let context = end - (changed + 1);
    let kept = if generated && context > GLUE_REACH {
        0
    } else {
        context.min(GLUE_REACH)
    };
    roles[changed + 1 + kept..].fill(Diff::None);
}

/// The old and new line counts of `@@ -a,b +c,d @@`; one when left out. What
/// follows a hunk's last line belongs to whatever printed next, however it
/// is indented.
fn hunk_lines(header: &str) -> Option<(usize, usize)> {
    let mut ranges = header.strip_prefix("@@ ")?.split(' ');
    let mut count = |sign: char| -> Option<usize> {
        let range = ranges.next()?.strip_prefix(sign)?;
        match range.split_once(',') {
            Some((_, lines)) => lines.parse().ok(),
            None => range.parse::<usize>().ok().map(|_| 1),
        }
    };
    Some((count('-')?, count('+')?))
}

/// Lockfiles and generated or minified files: their diff is churn, not
/// evidence about the change.
fn generated_file(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    matches!(
        name,
        "Cargo.lock"
            | "package-lock.json"
            | "yarn.lock"
            | "pnpm-lock.yaml"
            | "poetry.lock"
            | "uv.lock"
            | "go.sum"
            | "Gemfile.lock"
            | "composer.lock"
    ) || [".min.js", ".min.css", ".map"]
        .iter()
        .any(|suffix| name.ends_with(suffix))
}

/// One file of a `diff --git` listing: its header line, the line after its
/// last, its path and its changed lines.
struct DiffSection {
    header: usize,
    end: usize,
    path: String,
    added: usize,
    removed: usize,
    generated: bool,
}

impl DiffSection {
    /// Changed lines per thousand lines of the section, at least 1.
    fn density(&self) -> u16 {
        let lines = (self.end - self.header).max(1);
        ((self.added + self.removed) * 1000 / lines).clamp(1, 1000) as u16
    }
}

/// The `diff --git` sections of a record classified by `diff_roles`. A
/// section ends at the next file header or commit, or where the diff does:
/// the output of a command run after `git diff` is no part of its last file.
fn diff_sections(views: &[Cow<'_, str>], roles: &[Diff]) -> Vec<DiffSection> {
    let mut sections: Vec<DiffSection> = Vec::new();
    for (i, view) in views.iter().enumerate() {
        if matches!(roles[i], Diff::File | Diff::None)
            && let Some(last) = sections.last_mut()
            && last.end == usize::MAX
        {
            last.end = i;
        }
        if roles[i] == Diff::File {
            if let Some(rest) = view.strip_prefix("diff --git ") {
                let path = rest
                    .rsplit_once(" b/")
                    .map_or(rest, |(_, path)| path)
                    .to_owned();
                sections.push(DiffSection {
                    header: i,
                    end: usize::MAX,
                    generated: generated_file(&path),
                    path,
                    added: 0,
                    removed: 0,
                });
            }
        } else if roles[i] == Diff::Change
            && let Some(last) = sections.last_mut()
            && last.end == usize::MAX
        {
            if view.starts_with('+') {
                last.added += 1;
            } else {
                last.removed += 1;
            }
        }
    }
    if let Some(last) = sections.last_mut()
        && last.end == usize::MAX
    {
        last.end = views.len();
    }
    // A hunk without a line added or removed is in a form that marks its
    // changes otherwise (`--word-diff`): there is no count to give.
    for section in &mut sections {
        let mut roles = roles[section.header..section.end].iter();
        section.generated &=
            section.added + section.removed > 0 || !roles.any(|&role| role == Diff::Hunk);
    }
    sections
}

/// At most three visible characters: a closing brace, a blank line, a gutter.
fn is_trivial(line: &str) -> bool {
    line.chars().filter(|c| !c.is_whitespace()).take(4).count() <= 3
}

/// Text selection: tiers are filled alternately from the head and the tail so the final summary survives a flood of early diagnostics. When the
/// view carries diagnostics and cannot show every ordinary line anyway,
/// ordinary lines stop at a quarter of `budget`, so the view ends where the
/// evidence does instead of filling up with noise. `available` may exceed
/// `budget` on a second pass that spends range-block savings, which must not
/// raise that ceiling.
/// The fill order of `select_tiers`, computed once for every refill pass.
struct Tiers {
    /// Units in fill order: tier by tier, alternating head and tail.
    order: Vec<usize>,
    /// Each tier's (priority, end in `order`, total size).
    tiers: Vec<(u8, usize, usize)>,
    /// Smallest unit size from each position of `order` to its end: once the
    /// remaining budget is below it, no later unit can be selected.
    smallest_after: Vec<usize>,
    diagnostics: bool,
}
impl Tiers {
    fn new(units: &[Unit<'_>]) -> Self {
        let mut order = Vec::with_capacity(units.len());
        let mut tiers = Vec::with_capacity(5);
        for priority in [4, 3, 2, 1, 0] {
            let mut tier: Vec<usize> = (0..units.len())
                .filter(|&i| units[i].priority == priority)
                .collect();
            // Stable: source order within each part.
            tier.sort_by_key(|&i| units[i].late());
            let on_time = tier.partition_point(|&i| !units[i].late());
            let (tier_first, tier_late) = tier.split_at_mut(on_time);
            for part in [tier_first, tier_late] {
                if part.iter().any(|&i| units[i].weight > 0) {
                    // Weighted units fill in weight order (stable: source
                    // order within a weight), unweighted ones after them.
                    part.sort_by_key(|&i| std::cmp::Reverse(units[i].weight));
                    order.extend(part.iter());
                } else {
                    order.extend(inward(part.len()).map(|k| part[k]));
                }
            }
            let total = tier.iter().map(|&i| units[i].size).sum();
            tiers.push((priority, order.len(), total));
        }
        let mut smallest_after = vec![usize::MAX; order.len() + 1];
        for k in (0..order.len()).rev() {
            smallest_after[k] = smallest_after[k + 1].min(units[order[k]].size);
        }
        Self {
            order,
            tiers,
            smallest_after,
            // A line an anchor ranked up is no outcome: it does not cap the
            // ordinary lines around it, or a source read that names a prompt
            // term would show a quarter of its budget. Nor does a phrase: what
            // it says may be told by the lines it stands among.
            diagnostics: units
                .iter()
                .any(|u| u.passed || matches!(u.priority, 2 | 3) && !u.anchored && !u.phrase),
        }
    }
}

fn select_tiers(units: &[Unit<'_>], plan: &Tiers, available: usize, budget: usize) -> Vec<usize> {
    let mut selected = vec![false; units.len()];
    let mut used = 0;
    let mut start = 0;
    'tiers: for &(priority, end, total) in &plan.tiers {
        let cap = if priority == 0 && plan.diagnostics && total > available.saturating_sub(used) {
            budget / ORDINARY_SHARE
        } else {
            available
        };
        let mut tier_used = 0;
        for k in start..end {
            if available.saturating_sub(used) < plan.smallest_after[k] {
                break 'tiers;
            }
            let i = plan.order[k];
            let size = units[i].size;
            if size <= available.saturating_sub(used) && tier_used + size <= cap {
                selected[i] = true;
                used += size;
                tier_used += size;
            }
        }
        start = end;
    }
    selected
        .into_iter()
        .enumerate()
        .filter_map(|(i, yes)| yes.then_some(i))
        .collect()
}

fn consecutive(a: &Unit<'_>, b: &Unit<'_>) -> bool {
    match (a.block(), b.block()) {
        (Some(x), Some(y)) => std::ptr::eq(a.record, b.record) && y == x + 1,
        _ => false,
    }
}

/// Text rendering: three or more consecutive plain lines become one
/// `source:a-b` block whose lines are indented by a single space. In a
/// search (`totals`), two or more consecutive plain lines of one
/// file become `source:a-b file=PATH` and each line is shown without its
/// `PATH:` or `PATH-` prefix; the file's first block counts the matches not
/// shown (`more=N`).
/// `bare` writes every label without its `source:`, as units were measured.
fn render(
    units: &[Unit<'_>],
    selected: &[usize],
    totals: Option<&HashMap<String, usize>>,
    bare: bool,
    output: &mut String,
) {
    use std::fmt::Write;
    // A context line's path is one a match of this search has: a date
    // (`2026-12-01`) reads as line 12 of `2026`.
    fn file_in<'u>(
        totals: Option<&HashMap<String, usize>>,
        unit: &'u Unit<'_>,
    ) -> Option<(&'u str, bool)> {
        unit.block()?;
        search_line(unit.line.as_deref()?, |path| {
            totals.is_some_and(|t| t.contains_key(path))
        })
    }
    let paths = totals;
    // A match cut for its length is shown, and so are those a unit stands for.
    let mut shown: HashMap<&str, usize> = HashMap::default();
    if totals.is_some() {
        for unit in selected.iter().map(|&k| &units[k]) {
            if !unit.matches.is_empty() {
                for (path, n) in &unit.matches {
                    *shown.entry(path).or_default() += n;
                }
            } else if let Some((path, true)) =
                unit.line.as_deref().and_then(|l| search_line(l, |_| false))
            {
                *shown.entry(path).or_default() += match unit.label {
                    Label::Run { n, .. } | Label::Repeat { n, .. } | Label::Similar { n, .. } => n,
                    Label::Line(_) | Label::Prefix(_) => 1,
                };
            }
        }
    }
    let mut counted: HashSet<&str> = HashSet::default();
    let mut i = 0;
    while i < selected.len() {
        if let Some(totals) = totals
            && let Some((path, _)) = file_in(paths, &units[selected[i]])
        {
            let mut j = i;
            while j + 1 < selected.len()
                && consecutive(&units[selected[j]], &units[selected[j + 1]])
                && file_in(paths, &units[selected[j + 1]]).is_some_and(|(p, _)| p == path)
            {
                j += 1;
            }
            if j > i {
                let (first, last) = (&units[selected[i]], &units[selected[j]]);
                if !bare {
                    let _ = write!(output, "{}:", first.record.source);
                }
                let _ = write!(
                    output,
                    "{}-{} file={path}",
                    first.block().unwrap(),
                    last.block().unwrap()
                );
                let more = totals.get(path).map_or(0, |t| {
                    t.saturating_sub(shown.get(path).copied().unwrap_or(0))
                });
                if more > 0 && counted.insert(path) {
                    let _ = write!(output, " more={more}");
                }
                output.push('\n');
                for &k in &selected[i..=j] {
                    output.push(' ');
                    output.push_str(&units[k].line.as_deref().unwrap()[path.len() + 1..]);
                    output.push('\n');
                }
                i = j + 1;
                continue;
            }
        }
        // In a search, a range block never runs from one file into another.
        let same_file = |a: usize, b: usize| {
            totals.is_none()
                || file_in(paths, &units[a]).map(|(p, _)| p)
                    == file_in(paths, &units[b]).map(|(p, _)| p)
        };
        let mut j = i;
        while j + 1 < selected.len()
            && consecutive(&units[selected[j]], &units[selected[j + 1]])
            && same_file(selected[j], selected[j + 1])
        {
            j += 1;
        }
        if j + 1 - i >= BLOCK_MIN_LINES {
            let (first, last) = (&units[selected[i]], &units[selected[j]]);
            if !bare {
                output.push_str(&first.record.source);
                output.push(':');
            }
            let _ = writeln!(
                output,
                "{}-{}",
                first.block().unwrap(),
                last.block().unwrap()
            );
            for &k in &selected[i..=j] {
                output.push(' ');
                output.push_str(units[k].line.as_deref().unwrap());
                output.push('\n');
            }
        } else {
            for &k in &selected[i..=j] {
                units[k].append(output, bare);
            }
        }
        i = j + 1;
    }
}

fn select(units: &[Unit<'_>], available: usize) -> Vec<usize> {
    let mut selected = vec![false; units.len()];
    let mut used = 0;
    // Units by tier, then from the head and the tail in turn, as for a text:
    // what a log ends with is not lost behind what it repeats.
    let mut tiers: [Vec<usize>; 10] = Default::default();
    for (i, unit) in units.iter().enumerate() {
        if unit.priority <= 4 {
            tiers[2 * (4 - unit.priority as usize) + usize::from(unit.late())].push(i);
        }
    }
    for tier in tiers {
        for i in inward(tier.len()).map(|k| tier[k]) {
            if units[i].size <= available.saturating_sub(used) {
                selected[i] = true;
                used += units[i].size;
            }
        }
    }
    selected
        .into_iter()
        .enumerate()
        .filter_map(|(i, yes)| yes.then_some(i))
        .collect()
}

/// Text selection and rendering, spending what range blocks save. Units are
/// measured as they are written, so the body is rendered once per pass.
fn fill(
    units: &[Unit<'_>],
    available: usize,
    totals: Option<&HashMap<String, usize>>,
    bare: bool,
) -> (String, Vec<usize>) {
    let plan = Tiers::new(units);
    let mut selected = select_tiers(units, &plan, available, available);
    let mut body = String::new();
    render(units, &selected, totals, bare, &mut body);
    // A block of short lines can cost more than their labels did: select for
    // what is left without the excess until the body fits.
    let mut room = available;
    while body.len() > available && !selected.is_empty() {
        room = room.saturating_sub(body.len() - available);
        selected = select_tiers(units, &plan, room, available);
        body.clear();
        render(units, &selected, totals, bare, &mut body);
    }
    // Range blocks cost less than the per-line labels selection counted.
    // Spend that slack on more evidence, re-measuring the rendered bytes
    // each time and keeping only a pass that still fits the budget.
    let mut extra = 0;
    for _ in 0..REFILL_PASSES {
        let slack = available.saturating_sub(body.len());
        if slack == 0 {
            break;
        }
        let more = select_tiers(units, &plan, available + extra + slack, available);
        let mut extended = String::new();
        render(units, &more, totals, bare, &mut extended);
        if more.len() <= selected.len() || extended.len() > available {
            break;
        }
        extra += slack;
        selected = more;
        body = extended;
    }
    (body, selected)
}

/// Failures listed on a test view's action line; the rest are counted.
const FAILURES_LISTED: usize = 5;
/// Longest entry of the action line, so one name cannot take the budget.
const FAILURE_ENTRY: usize = 160;

static CARGO_BLOCK: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"^---- (.+) stdout ----$").unwrap());
static CARGO_PANIC: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"^thread '([^']+)'(?: \(\d+\))? panicked at (\S+?):(\d+):\d+:?$").unwrap()
});
/// A binary's verdict and how many of its tests failed.
static CARGO_COUNT: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"^test result: (ok|FAILED)\. [0-9]+ passed; ([0-9]+) failed").unwrap()
});
static CARGO_RUNNING: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"^running [0-9]+ tests?$").unwrap());
static PYTEST_SUMMARY: LazyLock<regex::Regex> = LazyLock::new(|| {
    // A parameter may hold spaces: `test_x[foo bar]`.
    regex::Regex::new(r"^(FAILED|ERROR) (\S+?::[^\s\[]+\[.*?\]|\S+)(?: - .*)?$").unwrap()
});
/// pytest's last line, `== 1 failed, 4 passed in 0.31s ==`, bare with `-q`.
static PYTEST_TOTALS: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(
        r"^(?:=+ )?([0-9]+ [a-z]+(?: [a-z]+)*(?:, [0-9]+ [a-z]+(?: [a-z]+)*)*|no tests ran) in [0-9.]+s\b",
    )
    .unwrap()
});
static UNITTEST_RAN: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"^Ran [0-9]+ tests? in [0-9.]+s$").unwrap());
static PYTEST_SECTION: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"^_{3,} (.+?) _{3,}$").unwrap());
static PYTEST_LOCATION: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"^(\S+\.py):(\d+): ").unwrap());
static JEST_TITLE: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"^(?:  )?● (.+)$").unwrap());
/// The test file whose failures follow, as jest names it: its path, behind
/// a project's name and before its duration when it has them. It starts the
/// line and ends in a file name: what a test prints is indented, or free text.
static JEST_FILE: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"^ ?(?:FAIL|PASS)\s+(\S.*?\.[A-Za-z][A-Za-z0-9]*)(?:\s+\([^()]*\))?\s*$")
        .unwrap()
});
/// A failed test, or a file that could not run (`FAIL a.test.ts [ a.test.ts ]`),
/// behind its project's name when it has one (`|web|`).
static VITEST_TITLE: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"^\s*FAIL\s+((?:\|[^|]+\|\s+)?\S+)(?: > (.+)|\s+\[ \S+ \]\s*)$").unwrap()
});
/// The rule above vitest's failures: `⎯⎯⎯ Failed Tests 2 ⎯⎯⎯`.
static VITEST_RULE: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"^⎯+ Failed (Tests|Suites) ([0-9]+) ⎯+$").unwrap());
static VITEST_TOTALS: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"^\s+(Test Files|Tests)  (no tests|[0-9]+ .*\([0-9]+\))\s*$").unwrap()
});
static JS_LOCATION: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"(?:\(|at |❯ )([^()\s]+?):(\d+):\d+\)?\s*$").unwrap());
static GO_FAIL: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"^\s*--- FAIL: (\S+) \(").unwrap());
/// A package's result: what follows is another package's.
static GO_PACKAGE: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"^(?:ok|FAIL|\?)\s+\S+\t").unwrap());
static GO_MARKER: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"^=== (RUN|PAUSE|CONT|NAME)\s+(\S+)$").unwrap());
static GO_LOCATION: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"^\s+(\S+\.go):(\d+)(?::| \+0x|\s*$)").unwrap());

/// The source directory of the Go toolchain, by a frame any panic has.
static GO_TOOLCHAIN: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"^\s+(\S+/src/)(?:runtime/(?:panic|proc|signal_unix)|testing/testing)\.go:")
        .unwrap()
});

/// A recognized failure: its name and, when the output gives one, the
/// `file:line` to open first.
struct Failure {
    name: String,
    location: Option<String>,
}

/// Failures by what tells two of one name apart (the test binary, file or
/// package that has them), and their name.
type Named = Vec<(String, Failure)>;

/// What the test runners of an output report as failed.
#[derive(Default)]
struct Report {
    /// The failures the output names, in order of first appearance.
    named: Vec<Failure>,
    /// How many tests failed: each runner's own count where it printed one,
    /// the failures it names where it did not.
    failed: usize,
    /// Lines of the runs whose runner counted no failure: whatever they
    /// print, nothing failed there.
    passed: Vec<std::ops::Range<usize>>,
    seen: HashSet<(String, String)>,
}

impl Report {
    /// End one runner's run: the failures its lines name and how many it
    /// counted. Its count wins over the names: a name it does not count was
    /// printed by something else, one it counts and never names is still a
    /// failure.
    fn close(&mut self, named: Named, counted: Option<usize>, lines: std::ops::Range<usize>) {
        if counted == Some(0) {
            self.passed.push(lines);
            return;
        }
        // One failure reported twice, by a summary or a second run, is one.
        let total = named.len();
        let mut found: Vec<Failure> = Vec::new();
        for (scope, failure) in named {
            if self.seen.insert((scope, failure.name.clone())) {
                found.push(failure);
            }
        }
        let again = total - found.len();
        let count = counted.map_or(found.len(), |n| n.saturating_sub(again));
        found.truncate(count);
        self.failed += count;
        self.named.append(&mut found);
    }
}

/// Failures of cargo test, pytest, jest, vitest and go test. Empty when the
/// output matches none of them: nothing is guessed.
///
/// A runner prints a passing test's output, a log line or a warning in the
/// shapes it reports failures in (`---- name stdout ----`, `ERROR x`, `●`), so
/// a name counts on evidence that it failed: where it stands, and what the
/// runner's own totals say of the run. Totals are printed by tests as well, by
/// one that runs another suite or checks a parser of such lines: totals that
/// count no failure below what only a failed run prints are not the run's, and
/// the failure stands.
///
/// Two failures of one name are two failures when they come from different
/// test binaries, files or packages (every crate has a `tests::it_works`):
/// a count that merges them says fewer tests fail than do.
fn failures(text: &str) -> Report {
    let views: Vec<_> = plain_lines(text).collect();
    let lines: Vec<&str> = views.iter().map(|l| l.trim_end_matches('\r')).collect();
    let mut report = Report::default();
    cargo_failures(&lines, &mut report);
    pytest_failures(&lines, &mut report);
    unittest_passes(&lines, &mut report);
    jest_failures(&lines, &mut report);
    vitest_failures(&lines, &mut report);
    go_failures(&lines, &mut report);
    report
}

/// The lines of a runner's output, without the colours it was told to print:
/// `FAILED` or `ok` between two of them is what the line says all the same.
/// Nor does a line begin with the one it was drawn over (`\r`, or an erased
/// line). Nothing else changes: a colour on one line does not decide how the
/// others are read.
fn plain_lines(text: &str) -> impl Iterator<Item = Cow<'_, str>> {
    let coloured = memchr::memchr(0x1b, text.as_bytes()).is_some();
    text.lines().map(move |line| match coloured {
        true => {
            let drawn = line.rsplit_once("\x1b[2K").map(|(_, drawn)| drawn);
            let plain = clean::without_escapes(drawn.unwrap_or(line));
            let blank = plain.trim_start_matches('\r').is_empty();
            let plain = if blank && drawn.is_some() {
                clean::without_escapes(line)
            } else {
                plain
            };
            match plain.trim_start_matches('\r') {
                shown if shown.len() == plain.len() => Cow::Owned(plain),
                shown => Cow::Owned(shown.to_owned()),
            }
        }
        false => Cow::Borrowed(line.trim_start_matches('\r')),
    })
}

/// The number in front of `word` in a runner's totals (`2 failed, 3 passed`).
fn counted(totals: &str, word: &str) -> usize {
    let words: Vec<&str> = totals
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    let of = |pair: &[&str]| pair[1] == word || pair[1].strip_suffix('s') == Some(word);
    words
        .windows(2)
        .filter(|pair| of(pair))
        .filter_map(|pair| pair[0].parse::<usize>().ok())
        .sum()
}

/// cargo test: `---- name stdout ----` with its panic location. Each binary
/// ends with its `test result:`, right after its own list of what failed.
/// With `--show-output` the tests that passed have such blocks as well, under
/// `successes:`.
fn cargo_failures(lines: &[&str], report: &mut Report) {
    #[derive(Default)]
    struct Binary<'t> {
        start: Option<usize>,
        /// Each block's name, line and section: whether it is the failures'.
        blocks: Vec<(&'t str, usize, Option<bool>)>,
        section: Option<bool>,
        /// The first block of the failures' section.
        failing: Option<&'t str>,
        /// Tests whose own line says `FAILED`.
        flagged: HashSet<&'t str>,
    }
    let location = |name: &str, block: usize| {
        lines[block + 1..]
            .iter()
            .take_while(|l| !CARGO_BLOCK.is_match(l))
            .find_map(|l| CARGO_PANIC.captures(l))
            .filter(|p| &p[1] == name)
            .map(|p| format!("{}:{}", &p[2], &p[3]))
    };
    // The names between the last `failures:` and the result at `end`.
    let listed = |end: usize| {
        let names = lines[..end].iter().rev().skip_while(|l| l.is_empty());
        let mut listed: Vec<&str> = names.map_while(|l| l.strip_prefix("    ")).collect();
        listed.reverse();
        let above = end
            - lines[..end]
                .iter()
                .rev()
                .take_while(|l| l.is_empty())
                .count();
        let header = above.checked_sub(listed.len() + 1);
        if header.is_none_or(|at| lines[at] != "failures:") {
            listed.clear();
        }
        listed
    };
    let mut ended = 0usize;
    let mut close = |binary: Binary<'_>, listed: Vec<&str>, failed: Option<usize>, end: usize| {
        let scope = format!("cargo {ended}");
        ended += 1;
        let start = binary.start.unwrap_or(end);
        let named: Named = if listed.is_empty() {
            let blocks = binary.blocks.iter().filter_map(|&(name, at, section)| {
                let location = location(name, at);
                let failed = section.unwrap_or_else(|| {
                    // The header above it was cut off.
                    location.is_some()
                        || binary.flagged.contains(name)
                        || failed.is_some_and(|n| n > 0)
                });
                failed.then(|| (name.to_owned(), location))
            });
            blocks
                .map(|(name, location)| (scope.clone(), Failure { name, location }))
                .collect()
        } else {
            let mut at: HashMap<&str, usize> = HashMap::default();
            for &(name, line, section) in &binary.blocks {
                if section != Some(false) {
                    at.entry(name).or_insert(line);
                }
            }
            // A block is searched once, however often its name is listed.
            let mut places: HashMap<&str, Option<String>> = HashMap::default();
            for &name in &listed {
                places
                    .entry(name)
                    .or_insert_with(|| at.get(name).and_then(|&block| location(name, block)));
            }
            let failure = |name: &str| Failure {
                name: name.to_owned(),
                location: places[name].clone(),
            };
            listed
                .into_iter()
                .map(|name| (scope.clone(), failure(name)))
                .collect()
        };
        report.close(named, failed, start..end + 1);
    };
    let mut binary = Binary::default();
    for (i, line) in lines.iter().enumerate() {
        if let Some(result) = CARGO_COUNT.captures(line) {
            let failed = result[2].parse().unwrap_or(usize::MAX);
            let failed = (&result[1] == "ok" || failed > 0).then_some(failed);
            let names = match failed {
                Some(1..) => listed(i),
                _ => Vec::new(),
            };
            // One a failed test printed: it knows nothing of that failure.
            let printed = if failed == Some(0) {
                binary.failing.is_some() || !binary.flagged.is_empty()
            } else {
                !names.is_empty() && binary.failing.is_some_and(|name| !names.contains(&name))
            };
            if !printed {
                close(std::mem::take(&mut binary), names, failed, i);
            }
        } else if let Some(block) = CARGO_BLOCK.captures(line) {
            let name = block.get(1).unwrap().as_str();
            binary.blocks.push((name, i, binary.section));
            if binary.section == Some(true) {
                binary.failing.get_or_insert(name);
            }
        } else if binary.failing.is_some()
            && (*line == "successes:" || CARGO_RUNNING.is_match(line))
        {
            // The failures come last: their output, up to the result.
        } else if CARGO_RUNNING.is_match(line) {
            // A binary that crashed has no result of its own.
            if binary.start.is_some() || !binary.blocks.is_empty() {
                close(std::mem::take(&mut binary), Vec::new(), None, i - 1);
            }
            binary.start = Some(i);
        } else if *line == "successes:" || *line == "failures:" {
            binary.section = Some(*line == "failures:");
        } else if let Some(name) = line
            .strip_prefix("test ")
            .and_then(|l| l.strip_suffix(" ... FAILED"))
        {
            binary.flagged.insert(name);
        }
    }
    if !binary.blocks.is_empty() {
        close(binary, Vec::new(), None, lines.len() - 1);
    }
}

/// pytest: the `FAILED`/`ERROR` lines of its summary, with the deepest
/// location of their section. A log line a test wrote (`ERROR app.db - ...`)
/// starts the same way: only the lines below `short test summary info` are
/// the summary, or, where that was cut off, those that name a test or a file.
fn pytest_failures(lines: &[&str], report: &mut Report) {
    let sections: Vec<(usize, &str)> = lines
        .iter()
        .enumerate()
        .filter_map(|(i, l)| {
            PYTEST_SECTION
                .captures(l)
                .map(|c| (i, c.get(1).unwrap().as_str()))
        })
        .collect();
    // What each section is about, as the summary names it: a test that failed
    // and its teardown that did too have one each.
    let about: Vec<(&str, &str)> = sections
        .iter()
        .map(|&(_, title)| {
            ["ERROR at setup of ", "ERROR at teardown of "]
                .iter()
                .find_map(|prefix| title.strip_prefix(prefix))
                .map_or(("FAILED", title), |test| ("ERROR", test))
        })
        .collect();
    // Sections by the test they name: `test_x`, the `test_x` of
    // `TestCase.test_x`, or the file of `ERROR collecting FILE`.
    let mut titles: HashMap<(&str, &str), Vec<usize>> = HashMap::default();
    for (k, &(kind, title)) in about.iter().enumerate() {
        let named = match title.strip_prefix("ERROR collecting ") {
            Some(file) => ("ERROR", file),
            None => {
                let named = title.find('[').unwrap_or(title.len());
                let test = &title[title[..named].rfind('.').map_or(0, |i| i + 1)..];
                (kind, test)
            }
        };
        titles.entry(named).or_default().push(k);
    }
    // Sections by their whole title, `TestCase.test_x`: two classes may each
    // have a test of this name.
    let mut whole: HashMap<(&str, &str), Vec<usize>> = HashMap::default();
    for (k, &named) in about.iter().enumerate() {
        whole.entry(named).or_default().push(k);
    }
    // The last `file:line` of each section, and the first section of a title
    // (a whole one or not) that goes through a file. Read once, and only when
    // a summary asks.
    type Located<'t> = (
        Vec<Option<(&'t str, &'t str)>>,
        HashMap<(bool, (&'t str, &'t str), &'t str), usize>,
    );
    let read_sections = || -> Located<'_> {
        let mut last = vec![None; sections.len()];
        let mut through = HashMap::default();
        for (test, titled) in &titles {
            for &k in titled {
                let title = about[k];
                let start = sections[k].0 + 1;
                let end = sections.get(k + 1).map_or(lines.len(), |s| s.0);
                for location in lines[start..end]
                    .iter()
                    .take_while(|l| !l.starts_with("====="))
                    .filter_map(|l| PYTEST_LOCATION.captures(l))
                {
                    let part = |n: usize| location.get(n).unwrap().as_str();
                    last[k] = Some((part(1), part(2)));
                    if titled.len() > 1 {
                        through.entry((false, *test, part(1))).or_insert(k);
                        through.entry((true, title, part(1))).or_insert(k);
                    }
                }
            }
        }
        (last, through)
    };
    let located: std::cell::LazyCell<Located<'_>, _> = std::cell::LazyCell::new(read_sections);
    let failure = |(kind, id): (&str, &str)| {
        // A parameter is part of the test's name, whatever it holds.
        let named = id.find('[').unwrap_or(id.len());
        let test = id[..named].rfind("::").map_or(id, |i| &id[i + 2..]);
        let file = id[..named].split("::").next().unwrap_or(id);
        // Two files may each fail a test of this name: its section is the
        // one that goes through its own file. One that no section names for
        // sure gets no location rather than another test's.
        let title = id.get(file.len() + 2..).unwrap_or("");
        let title = match title.find('[') {
            Some(i) => title[..i].replace("::", ".") + &title[i..],
            None => title.replace("::", "."),
        };
        let (exact, test, titled) = match whole.get(&(kind, title.as_str())) {
            Some(titled) => (true, title.as_str(), titled.as_slice()),
            None => (
                false,
                test,
                titles.get(&(kind, test)).map_or(&[][..], Vec::as_slice),
            ),
        };
        let location = match titled {
            [] => None,
            [only] => Some(*only),
            _ => located.1.get(&(exact, (kind, test), file)).copied(),
        }
        .and_then(|k| located.0[k])
        .map(|(file, line)| format!("{file}:{line}"));
        let name = id.to_owned();
        // A test that fails and whose teardown does too is counted twice, as
        // `1 failed, 1 error`.
        (format!("pytest {kind}"), Failure { name, location })
    };
    let mut close = |ids: Vec<(&str, &str)>, failed: Option<usize>, run: std::ops::Range<usize>| {
        if failed == Some(0) {
            return report.close(Named::new(), failed, run);
        }
        report.close(ids.into_iter().map(failure).collect(), failed, run);
    };
    let mut start = None;
    // Where the last run ended: with `-q`, no line says where the next begins.
    let mut ended = 0;
    let mut summary = false;
    let mut ids: Vec<(&str, &str)> = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        if let Some(entry) = PYTEST_SUMMARY.captures(line) {
            let id = entry.get(2).unwrap().as_str();
            let named = &id[..id.find('[').unwrap_or(id.len())];
            if summary || named.contains("::") || named.ends_with(".py") {
                ids.push((entry.get(1).unwrap().as_str(), id));
            }
        } else if line.starts_with('=') && line.contains(" test session starts ") {
            start = Some(i);
        } else if line.starts_with('=') && line.contains(" short test summary info ") {
            summary = true;
            ids.clear();
        } else if let Some(totals) = PYTEST_TOTALS.captures(line) {
            let failed = counted(&totals[1], "failed") + counted(&totals[1], "error");
            if failed == 0 && summary && !ids.is_empty() {
                // Another run's: this one's summary names what failed.
                continue;
            }
            let quiet = if line.starts_with('=') { i } else { ended };
            let run = start.take().unwrap_or(quiet)..i + 1;
            close(std::mem::take(&mut ids), Some(failed), run);
            ended = i + 1;
            summary = false;
        }
    }
    if !ids.is_empty() {
        close(ids, None, 0..0);
    }
}

/// unittest names its failures as no other line does, and is not read for them.
/// A run that passed says so (`Ran 3 tests in 0.1s`, then `OK`), which clears
/// what its tests printed above.
fn unittest_passes(lines: &[&str], report: &mut Report) {
    let mut start = 0;
    let mut ran = false;
    for (i, line) in lines.iter().enumerate() {
        if UNITTEST_RAN.is_match(line) {
            ran = true;
        } else if ran && !line.is_empty() {
            if *line == "OK" || line.starts_with("OK (") {
                report.close(Named::new(), Some(0), start..i + 1);
            }
            start = i + 1;
            ran = false;
        }
    }
}

/// The first frame of a JavaScript failure outside `node_modules`, below its
/// title and above the next one.
fn js_location(lines: &[&str], from: usize) -> Option<String> {
    lines[from..]
        .iter()
        .take_while(|l| !JEST_TITLE.is_match(l) && !VITEST_TITLE.is_match(l))
        .filter(|l| !l.contains("node_modules"))
        .find_map(|l| JS_LOCATION.captures(l))
        .map(|c| format!("{}:{}", &c[1], &c[2]))
}

/// jest: the `●` titles below a file it marks `FAIL`. Its warnings (a
/// deprecated option, an open handle) and a test's console have such titles
/// too, and so does the output of other programs (`systemctl status`).
fn jest_failures(lines: &[&str], report: &mut Report) {
    /// The title of a file that could not run: it is counted as a suite only.
    const SUITE: &str = "Test suite failed to run";
    #[derive(Default)]
    struct Run<'t> {
        start: Option<usize>,
        /// File, title, its line and whether the file is marked `FAIL`.
        titles: Vec<(&'t str, &'t str, usize, bool)>,
        /// One of them is.
        marked: bool,
        tests: Option<usize>,
        suites: Option<usize>,
    }
    let mut close = |run: Run<'_>, end: usize| {
        let printed = run.tests.is_some() || run.suites.is_some();
        let failed = run.tests.unwrap_or(0).max(run.suites.unwrap_or(0));
        // Without the `FAIL` line, cut off, the totals or the title says it.
        let evidence = |(_, title, _, under): &(&str, &str, usize, bool)| {
            *under || (!run.marked && failed > 0) || title.starts_with("Validation Error")
        };
        let titles: Vec<_> = run.titles.into_iter().filter(evidence).collect();
        let broken: HashSet<&str> = titles
            .iter()
            .filter(|t| t.1 == SUITE)
            .map(|t| t.0)
            .collect();
        // Past twenty files each failure is printed twice.
        let mut once: HashSet<(&str, &str)> = HashSet::default();
        let named: Named = titles
            .iter()
            .filter(|t| once.insert((t.0, t.1)))
            .map(|&(file, title, at, _)| {
                let location = js_location(lines, at + 1);
                let name = title.to_owned();
                (format!("jest {file}"), Failure { name, location })
            })
            .collect();
        let counted = match run.tests.map(|tests| tests + broken.len()) {
            _ if printed && failed == 0 => Some(0),
            // A suite can fail for another reason than its tests.
            tests => tests.filter(|&n| n > 0),
        };
        report.close(named, counted, run.start.unwrap_or(end)..end + 1);
    };
    let mut run = Run::default();
    // The run ends with its totals: what follows is another command's.
    let mut end = 0;
    let (mut file, mut failing) = ("", false);
    for (i, line) in lines.iter().enumerate() {
        if let Some(title) = JEST_TITLE.captures(line) {
            let title = title.get(1).unwrap().as_str().trim();
            if title != "Console" && !title.ends_with("Warning:") && run.tests.is_none() {
                run.titles.push((file, title, i, failing));
                run.marked |= failing;
            }
        } else if VITEST_TITLE.is_match(line) {
            // Never a file, though its test may be named like one.
        } else if let Some(named) = JEST_FILE.captures(line) {
            if run.tests.is_some() {
                close(std::mem::take(&mut run), end);
            }
            run.start.get_or_insert(i);
            file = named.get(1).unwrap().as_str();
            failing = line.trim_start().starts_with("FAIL");
        } else if let Some(totals) = line.strip_prefix("Test Suites:") {
            run.suites = Some(counted(totals, "failed"));
        } else if let Some(totals) = line.strip_prefix("Tests:")
            && totals.contains(|c: char| c.is_ascii_digit())
        {
            // What follows its totals (open handles) is no failure.
            let failed = counted(totals, "failed");
            if failed == 0 && run.suites.unwrap_or(0) == 0 && run.marked {
                // A test's or another command's: a file failed above.
                run.suites = None;
                continue;
            }
            run.tests = Some(failed);
            end = i;
        }
    }
    if run.start.is_some() || !run.titles.is_empty() {
        let end = if run.tests.is_some() {
            end
        } else {
            lines.len() - 1
        };
        close(run, end);
    }
}

/// vitest: `FAIL file > name` titles, or `FAIL file [ file ]` for one that
/// could not run, below its `Failed Tests`/`Failed Suites` rule when it is in
/// the output: a test can print such a line as well.
fn vitest_failures(lines: &[&str], report: &mut Report) {
    #[derive(Default)]
    struct Run {
        start: Option<usize>,
        named: Named,
        ruled: bool,
        files: Option<usize>,
        /// Files that could not run: no test counts them.
        suites: usize,
    }
    let mut close = |run: Run, tests: Option<usize>, end: usize| {
        let printed = run.files.is_some() || tests.is_some();
        let failed = tests.unwrap_or(0) + run.suites;
        let counted = if !printed {
            None
        } else if failed.max(run.files.unwrap_or(0)) == 0 {
            Some(0)
        } else {
            (failed > 0).then_some(failed)
        };
        report.close(run.named, counted, run.start.unwrap_or(end)..end + 1);
    };
    let mut run = Run::default();
    for (i, line) in lines.iter().enumerate() {
        if let Some(title) = VITEST_TITLE.captures(line) {
            let name = match title.get(2) {
                Some(test) => format!("{} > {}", &title[1], test.as_str().trim()),
                None => title[1].to_owned(),
            };
            let location = js_location(lines, i + 1);
            run.named
                .push(("vitest".to_owned(), Failure { name, location }));
        } else if let Some(rule) = VITEST_RULE.captures(line) {
            if !std::mem::replace(&mut run.ruled, true) {
                run.named.clear();
            }
            if &rule[1] == "Suites" {
                run.suites = rule[2].parse().unwrap_or(0);
            }
        } else if let Some(totals) = VITEST_TOTALS.captures(line) {
            let failed = counted(&totals[2], "failed");
            if &totals[1] == "Test Files" {
                run.files = Some(failed);
            } else if failed == 0
                && run.files.unwrap_or(0) == 0
                && run.ruled
                && !run.named.is_empty()
            {
                // Another run's: this one listed its failures above.
                run.files = None;
            } else {
                close(std::mem::take(&mut run), Some(failed), i);
            }
        } else if line.starts_with(" RUN  v") {
            run.start = Some(i);
        }
    }
    if !run.named.is_empty() {
        close(run, None, lines.len() - 1);
    }
}

/// The subtests of a Go run by their path, one node per `/`-separated part:
/// a name is read once, however deep it is nested.
#[derive(Default)]
struct GoTests<'t> {
    /// Each test's parent and the first location logged by it or by one of
    /// its subtests since it last started.
    nodes: Vec<(u32, Option<String>)>,
    children: HashMap<(u32, &'t str), u32>,
}

impl<'t> GoTests<'t> {
    const ROOT: u32 = u32::MAX;
    fn node(&mut self, name: &'t str) -> u32 {
        name.split('/').fold(Self::ROOT, |parent, part| {
            let next = self.nodes.len() as u32;
            let node = *self.children.entry((parent, part)).or_insert(next);
            if node == next {
                self.nodes.push((parent, None));
            }
            node
        })
    }
    /// A location belongs to the test that logged it and to the tests it is
    /// nested in, unless they have one: a test that has one gave it to them.
    fn locate(&mut self, mut node: u32, location: &str) {
        while node != Self::ROOT && self.nodes[node as usize].1.is_none() {
            self.nodes[node as usize].1 = Some(location.to_owned());
            node = self.nodes[node as usize].0;
        }
    }
    fn location(&mut self, name: &'t str) -> Option<String> {
        let node = self.node(name);
        self.nodes[node as usize].1.clone()
    }
}

/// go test: `--- FAIL:`, or a test that panicked, with its log or frame
/// location. A package's `ok` line says that none of its tests failed.
fn go_failures(lines: &[&str], report: &mut Report) {
    // Where a Go test failed: its log line (`file_test.go:N:`) or, after a
    // panic, the deepest frame outside the Go toolchain (the crash site).
    // The toolchain's own frames tell where its sources are, and so which of
    // the others are the standard library's.
    let mut toolchains: Vec<&str> = Vec::new();
    for line in lines.iter().filter(|l| l.contains(".go:")) {
        if let Some(root) = GO_TOOLCHAIN.captures(line).and_then(|c| c.get(1))
            && !toolchains.contains(&root.as_str())
        {
            toolchains.push(root.as_str());
        }
    }
    let located = |l: &str| {
        (l.contains(".go:") && !l.contains("/src/runtime/") && !l.contains("/src/testing/"))
            .then(|| GO_LOCATION.captures(l))
            .flatten()
            .filter(|c| !toolchains.iter().any(|root| c[1].starts_with(root)))
            .map(|c| format!("{}:{}", &c[1], &c[2]))
    };
    /// What the lines below one lead to: a line with a location, or the
    /// result line of a test.
    #[derive(Clone, Copy)]
    enum Below {
        Location(usize),
        Result(usize),
        End,
    }
    let result = |at: usize| -> Option<&str> {
        let (_, test) = lines[at]
            .trim_start()
            .strip_prefix("--- ")?
            .split_once(": ")?;
        test.split_whitespace().next()
    };
    // The lines below a failure, up to the next test's: where a run without
    // `-v` logs it, and where a panic leaves its trace. The result lines of
    // its own subtests are part of its report, so a parent is located by
    // the subtest that failed, as it is with `-v`. Read once from the end,
    // since each test of a deep nest would read those below it again.
    let read_below = || -> Vec<Below> {
        let mut below = vec![Below::End; lines.len()];
        for i in (0..lines.len().saturating_sub(1)).rev() {
            let next = lines[i + 1];
            // Nor past the verdict of a package: the next one's lines follow.
            below[i] = if next.starts_with("=== ") || GO_PACKAGE.is_match(next) {
                Below::End
            } else if next.trim_start().starts_with("--- ") {
                result(i + 1).map_or(Below::End, |_| Below::Result(i + 1))
            } else if located(next).is_some() {
                Below::Location(i + 1)
            } else {
                below[i + 1]
            };
            // A subtest's own location, known by now, is its parent's.
            let Some(name) = result(i) else { continue };
            while let Below::Result(at) = below[i]
                && let Some(rest) = result(at).and_then(|test| test.strip_prefix(name))
                && rest.starts_with('/')
            {
                below[i] = below[at];
            }
        }
        below
    };
    let below: std::cell::LazyCell<Vec<Below>, _> = std::cell::LazyCell::new(read_below);
    let under = |at: usize| match below[at] {
        Below::Location(line) => located(lines[line]),
        _ => None,
    };
    // With `-v`, a test's output is streamed under the `=== RUN`, `=== CONT`
    // or `=== NAME` line that names it, and parallel tests interleave: every
    // `=== RUN` comes first, the logs later. A location therefore belongs to
    // the test named last, and to the tests it is nested in, never to
    // whichever test happened to start above it. One pass, so a run of
    // thousands of tests is not read again for each failure.
    let mut streaming: Option<u32> = None;
    let mut tests = GoTests::default();
    let mut package = String::from("go 0");
    let mut packages = 0usize;
    let mut start = None;
    let mut named = Named::new();
    // A test binary run by itself ends with its verdict alone, `PASS` or
    // `FAIL`, or panics. A `PASS` after a failure is another binary's or a
    // line a test logged.
    let (mut passes, mut fails) = (false, false);
    // The tests a panic was read in, each with whether something had failed
    // before: one that passes had another program print it.
    let mut panicked: Vec<(&str, bool)> = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        if line.trim_start().starts_with("--- PASS: ")
            && let Some(at) = panicked
                .iter()
                .position(|&(name, _)| result(i) == Some(name))
        {
            let (name, before) = panicked.remove(at);
            if let Some(at) = named.iter().rposition(|(_, f)| f.name == name) {
                named.remove(at);
            }
            fails = before || !panicked.is_empty();
        } else if let Some(fail) = GO_FAIL.captures(line) {
            let name = fail.get(1).unwrap().as_str();
            let location = tests.location(name).or_else(|| under(i));
            let name = name.to_owned();
            named.push((package.clone(), Failure { name, location }));
        } else if GO_PACKAGE.is_match(line) {
            let passed = (!line.starts_with("FAIL") && !fails).then_some(0);
            let run = start.take().unwrap_or(i)..i + 1;
            report.close(std::mem::take(&mut named), passed, run);
            packages += 1;
            package = format!("go {packages}");
            tests = GoTests::default();
            streaming = None;
            panicked.clear();
            (passes, fails) = (false, false);
        } else if let Some(marker) = GO_MARKER.captures(line) {
            let name = marker.get(2).unwrap().as_str();
            streaming = (&marker[1] != "PAUSE").then(|| tests.node(name));
            start.get_or_insert(i);
            if &marker[1] == "RUN" {
                // A test that panicked may have no `--- FAIL` line.
                let next = lines[i + 1..].iter().find(|l| {
                    l.starts_with("=== ") || l.starts_with("--- ") || l.starts_with("panic: ")
                });
                if next.is_some_and(|l| l.starts_with("panic: ")) {
                    let location = tests.location(name).or_else(|| under(i));
                    panicked.push((name, fails));
                    let name = name.to_owned();
                    named.push((package.clone(), Failure { name, location }));
                }
                // A rerun (`-count`) is located by its own lines.
                let node = tests.node(name);
                tests.nodes[node as usize].1 = None;
            }
        } else if let Some(test) = streaming
            && let Some(location) = located(line)
        {
            tests.locate(test, &location);
        } else {
            passes |= *line == "PASS";
            fails |= *line == "FAIL" || line.starts_with("panic: ");
        }
    }
    let passed = (passes && !fails).then_some(0);
    if let Some(start) = start.or((!named.is_empty()).then_some(0)) {
        report.close(named, passed, start..lines.len());
    }
}

/// The action line of a test view: `failed=N: name (file:line), ...`, at most
/// `FAILURES_LISTED` entries then `+M`, N being the runner's own count when it
/// printed one. Metadata computed from the output,
/// never text claimed to occur in it; None when no failure is recognized.
fn failure_line(text: &str) -> Option<String> {
    let Report {
        named: found,
        failed,
        ..
    } = failures(text);
    if found.is_empty() {
        return None;
    }
    let entries: Vec<String> = found
        .iter()
        .take(FAILURES_LISTED)
        .map(|f| {
            let entry = match &f.location {
                Some(location) => format!("{} ({location})", f.name),
                None => f.name.clone(),
            };
            match entry.char_indices().nth(FAILURE_ENTRY) {
                Some((cut, _)) => format!("{}…", &entry[..cut]),
                None => entry,
            }
        })
        .collect();
    let more = failed.saturating_sub(entries.len());
    let more = if more > 0 {
        format!(", +{more}")
    } else {
        String::new()
    };
    Some(format!("failed={failed}: {}{more}\n", entries.join(", ")))
}

/// Lines that report a failure in themselves, anchored where compilers,
/// runtimes and test runners write them: `error: ` and `error[E0308]: `
/// (rustc, cargo), `error TS2345:` (tsc), `FAIL`/`FAILED`/`--- FAIL:` (test
/// runners), an exception type name opening a line (`TypeError: x`,
/// Python's final traceback line, `java.lang.NullPointerException`, after
/// Java's `Exception in thread "main" `), pytest's `E   ` detail and
/// `npm ERR!`.
/// A summary that counts no failure (`test result: ok. 9 passed; 0 failed`)
/// matches none of them.
static FAILURE_REPORT: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(concat!(
        r"^(?:error(?:\[\w+\])?: |.*\berror TS[0-9]+: |\s*(?:FAIL|FAILED|--- FAIL:)(?:\s|$)",
        r#"|(?:Exception in thread "[^"]*" )?(?:[A-Za-z_$][\w$]*\.)*(?:[A-Z]\w*)?(?:Error|Exception)(?::|$)"#,
        r"|E {2,}\S|npm ERR! )"
    ))
    .unwrap()
});
/// Failure reports kept in a signature: enough to tell two failures apart.
const SIGNATURE_LINES: usize = 64;
/// Bytes of a failure label: what a loop note quotes back.
const SIGNATURE_LABEL: usize = 80;

/// What an output reports as failing, independent of timings, counters and
/// addresses: a 16-hex-character hash of its recognized test failures and
/// failure lines (each masked by its template, sorted, deduplicated), and
/// the first of them as a short label. None when the output reports no
/// failure: a passing run never has a signature.
pub fn failure_signature(text: &str) -> Option<(String, String)> {
    signature(failures(text), text)
}

/// The same for the output of a command that failed. Where the totals count no
/// failed test, something else failed it (a coverage threshold, an unhandled
/// error), and the lines that say so stand among the run's own.
pub fn failed_command_signature(text: &str) -> Option<(String, String)> {
    let mut report = failures(text);
    if report.named.is_empty() {
        report.passed.clear();
    }
    signature(report, text)
}

fn signature(report: Report, text: &str) -> Option<(String, String)> {
    let mut reports: BTreeSet<String> = report
        .named
        .into_iter()
        .map(|f| format!("test {}", f.name))
        .collect();
    let mut label = reports.first().map(|r| r["test ".len()..].to_owned());
    let mut key = String::new();
    // Lines a passing run printed: an error its tests expected or logged.
    let mut passed = report.passed;
    passed.sort_unstable_by_key(|run| run.start);
    let mut passed = passed.into_iter().peekable();
    for (i, line) in text.lines().enumerate() {
        if reports.len() >= SIGNATURE_LINES {
            break;
        }
        while passed.next_if(|run| run.end <= i).is_some() {}
        if passed.peek().is_some_and(|run| run.contains(&i)) {
            continue;
        }
        // Colored runners wrap `FAIL` in escapes: match the display copy.
        let line = clean::line_view(line);
        if !FAILURE_REPORT.is_match(&line) {
            continue;
        }
        clean::template_into(&line, &mut key);
        if label.is_none() {
            label = Some(line.trim().to_owned());
        }
        reports.insert(std::mem::take(&mut key));
    }
    let label: String = label?.chars().filter(|c| !c.is_control()).collect();
    let label = match label.char_indices().nth(SIGNATURE_LABEL) {
        Some((cut, _)) => format!("{}…", &label[..cut]),
        None => label,
    };
    let joined = reports.into_iter().collect::<Vec<_>>().join("\n");
    let hash = crate::store::digest(joined.as_bytes());
    Some((crate::session::short(&hash).to_owned(), label))
}

static CARGO_RESULT: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"^test result: (?:ok|FAILED)\. (\d+) passed; (\d+) failed; (\d+) ignored;")
        .unwrap()
});

/// Where a totals line's sums come from, on the line itself.
const TOTALS_SOURCE: &str = "(every test result line, omitted ones included)";

/// The totals of a cargo test run over several test binaries:
/// `totals runs=N passed=P failed=F ignored=I (every test result line, omitted
/// ones included)`, since a view rarely has room for all of them and a reader
/// summing the ones shown gets a wrong count; the parenthesis says so, or a
/// reader may trust its own partial sum over the line. None below two such
/// lines: one is its own total.
fn totals_line(text: &str) -> Option<String> {
    let mut sums = [0u64; 3];
    let mut runs = 0usize;
    for line in plain_lines(text) {
        if let Some(result) = CARGO_RESULT.captures(line.trim_end_matches('\r')) {
            runs += 1;
            for (sum, k) in sums.iter_mut().zip(1..) {
                *sum = sum.saturating_add(result[k].parse().unwrap_or(u64::MAX));
            }
        }
    }
    (runs >= 2).then(|| {
        format!(
            "totals runs={runs} passed={} failed={} ignored={} {TOTALS_SOURCE}\n",
            sums[0], sums[1], sums[2]
        )
    })
}

/// The header that frames a view, written once its omissions are known.
/// Budgets reserve what it actually takes.
struct Frame {
    scan_complete: bool,
    /// Values of the source that no record has (see `Dataset::repeated_keys`).
    dropped: usize,
}

impl Frame {
    fn new(data: &Dataset) -> Self {
        Self {
            scan_complete: data.scan_complete,
            dropped: data.skipped.get(REPEATED_KEYS).copied().unwrap_or(0),
        }
    }
    /// The widest header a view of `units` units can carry.
    fn reserve(&self, units: usize) -> usize {
        self.header(units, units).len()
    }
    /// The header of a complete view.
    fn complete_reserve(&self) -> usize {
        self.header(0, 0).len()
    }
    fn complete(&self, table: &str) -> String {
        self.header(0, 0) + table
    }
    fn finish(&self, body: &str, omitted: usize) -> String {
        self.finish_abridged(body, omitted, 0)
    }
    /// `finish` for a body of which `abridged` units are shown in part.
    fn finish_abridged(&self, body: &str, omitted: usize, abridged: usize) -> String {
        self.header(omitted, abridged) + body
    }
    /// The header with the placeholder ID.
    fn header(&self, omitted: usize, abridged: usize) -> String {
        let abridged = abridged + self.dropped;
        header(PLACEHOLDER_ID, omitted, abridged, self.scan_complete)
    }
}

/// A read of several whole files (`cat a.tsx b.tsx c.tsx`) too large to show
/// whole: whole files in command order while they fit, then the first lines
/// of the first file left out. Every block is labelled with its file and its
/// lines in that file (`b.tsx:1-205`, lines indented by one space), and every
/// line left out is named by file and range (`c.tsx:1-167 omitted`), so a
/// view never shows lines scattered across files it does not name. None when
/// `files` do not cover `text` or no line fits.
fn files_view(
    text: &str,
    files: &[(String, usize)],
    budget: usize,
    frame: &Frame,
) -> Option<(String, usize)> {
    use std::fmt::Write;
    let mut parts: Vec<(&str, Vec<&str>)> = Vec::with_capacity(files.len());
    let mut at: usize = 0;
    for (name, len) in files {
        let part = text.get(at..at.checked_add(*len)?)?;
        parts.push((name, part.split_inclusive('\n').collect()));
        at += len;
    }
    if at != text.len() {
        return None;
    }
    let total: usize = parts.iter().map(|(_, lines)| lines.len()).sum();
    // Bytes of a block's label, and of its lines as written.
    let label = |name: &str, lines: usize| name.len() + 1 + 1 + 1 + digits(lines) + 1;
    let written = |line: &str| 1 + line.len() + usize::from(!line.ends_with('\n'));
    // The widest omission note a file can need: `name:a-b omitted`.
    let note =
        |name: &str, lines: usize| name.len() + 1 + 2 * digits(lines) + 1 + " omitted\n".len();
    let notes: usize = parts
        .iter()
        .filter(|(_, lines)| !lines.is_empty())
        .map(|(name, lines)| note(name, lines.len()))
        .sum();
    let mut left = budget.checked_sub(frame.reserve(total) + notes)?;
    let mut shown = vec![0; parts.len()];
    for (i, (name, lines)) in parts.iter().enumerate() {
        let cost = label(name, lines.len()) + lines.iter().map(|l| written(l)).sum::<usize>();
        if !lines.is_empty() && cost <= left {
            left -= cost;
            left += note(name, lines.len());
            shown[i] = lines.len();
        }
    }
    if let Some(i) = (0..parts.len()).find(|&i| shown[i] < parts[i].1.len()) {
        let (name, lines) = &parts[i];
        if let Some(mut room) = left.checked_sub(label(name, lines.len())) {
            for line in lines {
                match room.checked_sub(written(line)) {
                    Some(rest) => room = rest,
                    None => break,
                }
                shown[i] += 1;
            }
        }
    }
    let kept: usize = shown.iter().sum();
    if kept == 0 {
        return None;
    }
    let mut body = String::new();
    for ((name, lines), &k) in parts.iter().zip(&shown) {
        if k > 0 {
            let _ = writeln!(body, "{name}:1-{k}");
            for line in &lines[..k] {
                body.push(' ');
                body.push_str(line);
                if !line.ends_with('\n') {
                    body.push('\n');
                }
            }
        }
        if k < lines.len() {
            let _ = writeln!(body, "{name}:{}-{} omitted", k + 1, lines.len());
        }
    }
    let output = frame.finish(&body, total - kept);
    (output.len() <= budget).then_some((output, kept))
}

/// Selected units shown in part: lines cut behind `text_truncated`, lines
/// whose carriage returns overwrote text that is not shown, and `similar=N`
/// groups, whose members differ from the line shown (an exact `repeat=N`
/// hides nothing).
fn cut(units: &[Unit<'_>], selected: &[usize]) -> usize {
    selected
        .iter()
        .filter(|&&i| {
            units[i].truncated > 0
                || units[i].rewritten
                || matches!(units[i].label, Label::Similar { .. })
        })
        .count()
}

/// `original` is the text the records were parsed from, when there is one:
/// it is shown line by line when no whole JSON record fits.
fn view(
    data: &Dataset,
    budget: usize,
    original: Option<&str>,
    max_units: usize,
    kind: Kind,
    anchoring: &mut Anchoring<'_>,
) -> Result<(String, usize)> {
    ensure!(
        (512..=1024 * 1024).contains(&budget),
        "internal compact budget must be 512..1048576"
    );
    let count = data
        .records
        .iter()
        .try_fold(0usize, |n, r| {
            n.checked_add(if r.value.is_some() {
                1
            } else {
                clean::line_count(&r.text)
            })
        })
        .unwrap_or(usize::MAX);
    ensure!(
        count <= max_units,
        "compact input exceeds {max_units} units; use an explicit query"
    );
    let frame = Frame::new(data);
    let available = budget.saturating_sub(frame.reserve(count));
    let uniform = compact_table::uniform(data);
    // Tables name constant columns once; a complete one needs no indices,
    // its rows being every record in order.
    if uniform {
        let indices: Vec<_> = (0..data.records.len()).collect();
        if let Some(table) = compact_table::encode(
            data,
            &indices,
            false,
            budget.saturating_sub(frame.complete_reserve()),
        ) {
            return Ok((frame.complete(&table), indices.len()));
        }
    }
    if let [record] = data.records.as_slice()
        && let Some(value) = &record.value
        && let Some(table) =
            compact_table::envelope(value, budget.saturating_sub(frame.complete_reserve()))
    {
        return Ok((frame.complete(&table), 1));
    }
    // A view of the one `input` text labels its lines by number alone.
    let bare = kind.bare
        && data
            .records
            .iter()
            .all(|r| r.value.is_none() && r.source == "input");
    // Matches per file of a search, for its `more=N` counts.
    let totals = kind.search.then(|| search_totals(data));
    let totals = totals.as_ref();
    // A path listing too long to show whole folds its large directories.
    if kind.search
        && let [record] = data.records.as_slice()
        && record.value.is_none()
        && record.text.len() > available
        && let Some((body, shown, omitted)) = listing_view(record, available, bare)
    {
        let output = frame.finish(&body, omitted);
        ensure!(output.len() <= budget, "compact metadata exceeds budget");
        return Ok((output, shown));
    }
    // Minified JSON too large to show whole (an API response on one line):
    // its objects' short fields as a table, rather than one cut line.
    // Only where whole records cannot be selected: one is a quarter of the
    // budget or more. Rows with a diagnostic or an anchor come first.
    let rank = |value: &serde_json::Value| {
        let says = |pattern| signal_value(value, &|s| diagnostic(pattern, s)).is_some();
        if says(&EXPLICIT) || anchoring.matches(&value.to_string()) {
            0
        } else if says(&STRONG) {
            1
        } else if says(&WEAK) {
            2
        } else {
            3
        }
    };
    if let Some(text) = original
        && clean::line_count(text) < data.records.len().max(2)
        && data.records.iter().any(|r| {
            r.value
                .as_ref()
                .is_some_and(|v| encoding::size(v, available / 4).is_none())
        })
        && let Some(projection) = compact_table::projection(data, available, &rank)
    {
        let omitted = projection.total - projection.shown;
        let output = frame.finish_abridged(&projection.text, omitted, projection.abridged);
        ensure!(output.len() <= budget, "compact metadata exceeds budget");
        return Ok((output, projection.shown));
    }
    let text_kind = Kind { bare, ..kind };
    anchoring.reset(available);
    let mut units = units(data, available, text_kind, anchoring);
    if uniform {
        // Exact row costs include positional provenance. Fixed schema/envelope
        // costs are counted on the JSON form the final table is fitted with.
        let columns = compact_table::columns(data).0;
        if let Some(empty) = compact_table::json_size(data, &[], true, available) {
            let varying_sources = data
                .records
                .iter()
                .any(|r| r.source != data.records[0].source);
            for (i, unit) in units.iter_mut().enumerate() {
                unit.size = compact_table::row_size(unit.record, &columns, available)
                    .unwrap_or(available + 1)
                    + digits(i)
                    + 2
                    + if varying_sources {
                        encoding::size(&unit.record.source, available).unwrap_or(available + 1) + 1
                    } else {
                        0
                    };
            }
            let indices = select(&units, available.saturating_sub(empty));
            if !indices.is_empty()
                && let Some(table) = compact_table::encode(data, &indices, true, available)
            {
                let output = frame.finish(&table, units.len() - indices.len());
                return Ok((output, indices.len()));
            }
        }
        // No table row fits: recompute ordinary-record costs before falling back.
        anchoring.reset(available);
        units = self::units(data, available, text_kind, anchoring);
    }
    let (body, selected) = fill(&units, available, totals, bare);
    if selected.is_empty()
        && let Some(text) = original
        && data.records.iter().any(|r| r.value.is_some())
    {
        // No whole JSON record fits: show the document by its source lines,
        // which keep absolute labels into the same original.
        let lines = clean::line_count(text);
        let record = Record {
            source: "input".into(),
            blob: data.records[0].blob.clone(),
            start_line: Some(1),
            end_line: Some(lines),
            text: text.to_owned(),
            value: None,
            omitted_lines: None,
            text_truncated: false,
        };
        let available = budget.saturating_sub(frame.reserve(lines));
        let mut seen = Seen::default();
        let mut units = Vec::new();
        anchoring.reset(available);
        // The document's own lines: the one `input` text.
        text_units(&record, available, kind, &mut seen, anchoring, &mut units);
        let (body, selected) = fill(&units, available, totals, kind.bare);
        let output =
            frame.finish_abridged(&body, units.len() - selected.len(), cut(&units, &selected));
        ensure!(output.len() <= budget, "compact metadata exceeds budget");
        return Ok((output, selected.len()));
    }
    let output = frame.finish_abridged(&body, units.len() - selected.len(), cut(&units, &selected));
    ensure!(output.len() <= budget, "compact metadata exceeds budget");
    Ok((output, selected.len()))
}
