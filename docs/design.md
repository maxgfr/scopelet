# Design and contracts

Scopelet computes on evidence before presenting it to an agent. It does not
intercept API traffic, modify model internals, rewrite conversation history or
call another model to compress data.

`Source -> Dataset -> operations -> immutable artifact -> bounded View` is the
single pipeline. The Rust library exposes the same types used by the CLI.
Request version is 1. Saved artifacts are schema 1 (records stored) or, for
automatic compression and for a recovery whose only record is a
whole stored text original (a blob paged or searched whose view is all of it,
such as a single long line), schema 2 (records named by their original blob).
Unknown request fields fail.

Source loading owns scope and freshness. A dataset carries full records,
snapshots, the number of examined files/streams and observed skip counts.
Filesystem ignores define the search domain; ignored descendants are not
enumerated and their count is not guessed. An include glob picks files inside
that domain and never widens it to a hidden or ignored one: a name that starts
with `.` stays out below the root, even when an ignore file takes it back
(`!.env.example`), which concerns what Git tracks. A glob is literal where an
ignore file would read a comment (`#notes/**`), and an empty one is refused,
since it would pick every file. Read failures and resource caps make
the scan incomplete. A repository is enumerated in path order from metadata,
and the file and byte caps apply in that order; files are then read, checked,
hashed and searched on up to eight worker threads (`SCOPELET_WORKERS` sets the
count) and assembled in path order, so the result and its artifact ID do not
depend on scheduling. Every scanned file gets a snapshot naming its content
hash, but only a file that produced a record has its original stored. External syntactic indexes and document extractors do not
certify completeness, so their datasets explicitly say so.

Operations own transformations. A count is the number of records at that stage,
not necessarily files, regex occurrences or all possible real-world entities.
JSONL ingestion is transactional; malformed input cannot produce a partial
aggregate. JSON numbers retain their source decimal representation. Groups
sort by key, or by decreasing count (ties by key) when the operation asks for
`order: count`, as the `--group` shortcut does. After `project`, records are
keyed by the pointers themselves, so a pointer that resolves nowhere falls back
to that literal key. `--top N` limits a JSON view to its first records; the
artifact keeps them all and the view counts them as omitted. Computed
values retain source provenance through the full artifact's snapshots.

Presentation owns the byte budget. `scan_complete` describes source traversal;
`display_complete` means the complete selected result is in this response with
no abridgements. `omitted_records` counts records absent from this particular
page, including previous pages. `next_offset` advances through the full result. When a single record cannot fit,
`blocked_record` identifies it and `next_offset` is null to prevent a retry loop.
An oversized record is not split in default: expand its blob by lines or raise
the budget. Ultra can abbreviate large text units and records omitted line
counts. A single line longer than its limit is cut on a character boundary and
marked `text_truncated`; a displayed record is never empty. Its information loss
is intentional and recoverable, not assumed safe. `expand --manifest` obeys the
same budget: it lists the first snapshots that fit and reports how many exist.

The artifact ID hashes the complete serialized dataset. Source blob IDs hash
original bytes. A schema-2 artifact carries the dataset's metadata and
snapshots and, instead of `records`, `records_from: {blob, format, source}`;
its ID hashes that exact JSON, which names the blob, so it is as immutable as
a stored copy. Readers verify the artifact, then the blob, and parse the
records again with the recorded format; a missing or damaged blob fails that
read while the metadata stays readable. A dataset read back carries its
records, so saving a query over it stores a self-contained schema-1 artifact.
`expand --manifest` reports `artifact_schema_version` when it is not 1. An
older binary rejects a schema-2 artifact (`missing field records`) rather than
misreading it. `expand` retrieves an immutable snapshot; an artifact used as a
new query source checks recorded local source hashes first. A changed or
deleted local source fails that query, while its old blob remains recoverable.
When every record was read straight from a local file (a repository scan),
only those files must be unchanged; another scanned file that changed is
counted anew in `skipped.changed_since_scan` with a note. Computed records and
extractions depend on every source, which must all be unchanged, and so does an
extraction that found nothing: "none" is stale once its document changed. Recovery
search reads an original that was not stored from its local file while that
file still has the recorded hash; otherwise it counts
`skipped.snapshot_not_retained` and marks the search incomplete.
Web extraction snapshots describe extracted text, not original HTML/PDF bytes;
the external engine's envelope is retained separately.

Limits: requests 1 MiB, 32 operations, each file 32 MiB, repository scan 20000
files/128 MiB, stored item 256 MiB, command capture 32 MiB per stream, default
command timeout 120 seconds (maximum 3600). New store directories are private on
Unix; existing directory permissions are preserved; writes are atomic (a synced temporary renamed into place, data flushed to the device without forcing a full disk cache flush) and content hashes are checked on reads, so an interrupted write yields a missing or rejected item, never a wrong one. Publishing bytes that are already stored reuses the existing item after comparing it with them; one that differs, at any length, is damaged and is replaced by a rename. Storage subdirectories get local `.ignore` and `.gitignore` markers so ordinary searches and Git staging do not re-ingest saved evidence. Existing markers and read-only caches are preserved; marker creation is skipped when permissions forbid it; explicit no-ignore searches can still include the cache. Storage grows
with distinct observations until a cleanup. One runs by itself at most once a day,
after the answer of a command that stores or reads evidence, or at a session
start: it removes what was unused for 30 days and, in a cache over 2 GiB, the least
recently used items down to that size, never one used within a week. Writing,
expanding or paging an item uses it, and an original stays as long as an
artifact that names it, so no reference a recent view shows expires. It takes
about a second, half of it at most to read artifacts, and the item it is reading
then is its last; the next pass goes on from there. What is
old by its date goes first, since nothing has to be read to be certain of it.
Which originals an artifact names never changes, so each is read once and what
it names is kept in `<cache>/clean-index`, with the files found to be no item.
That file ends with a hash of its content: one that is damaged, or that an
earlier version wrote without it, starts over, since an original is removed on
its word.
Until every artifact in use was read, no original goes; for the size, an
artifact goes without being read. A pass reads one artifact and removes one item
at least, however slow the disk, so the cache comes down to its limit over the
passes. It leaves a cache it sees for the first time alone for a day, and one
with a folder that is a symbolic link altogether, and writes what it
removed in `<cache>/last-clean`, whose date is the last pass;
`SCOPELET_AUTO_CLEAN=0` turns it off. Every cleanup retains blobs referenced by surviving artifacts, and
paging an artifact does not store it again. It reports the items and bytes it
removed, the bytes it kept and the corrupt artifacts it found. A surviving
artifact whose bytes no longer match its name is removed as corrupt (by the
daily cleanup when it first reads it, by `scopelet clean` always); one that
is intact but unreadable (a newer schema, a permission) is kept, and no
original is removed in that pass because the originals it names are unknown.
`--max-size` then evicts least recently modified items until the cache fits,
never one modified within the last hour, and removes an original only once no
surviving artifact names it. A file that has the name of an item and holds none
is not counted against the limit: no removal would make room for it. One that is
too large to be an item is told by its size, any other when it is read. Cleanup also removes per-context hook states (`<config>/sessions/`)
older than the age limit. Every cleanup, the daily one included, removes only
files it can recognise by name and content: an item whose name is the hash of
its bytes (or, for a damaged artifact, which begins as every artifact does), a
hook state or a waiting change that reads as one, a `last-runs` record, an index
of an earlier version. A damaged original cannot be told from a user's file: it
stays, and storing the same bytes again repairs it. `last-clean` and
`clean-index` are only written over what an earlier pass wrote. Cleanup leaves anything else in these directories alone, apart
from its aged temporaries in the reserved `.scopelet-write-` namespace (12 alphanumeric
suffix characters). Legacy `.tmp*` files are left alone because their owner
cannot be established from the name. An item used after a cleanup listed it is
kept. Run an explicit cleanup outside active operations: its age limit can be
shorter than the time a view stays in use.

Commands use argument vectors rather than shell interpolation, inherit the
caller's working directory/environment, and execute once. Stdin is closed.
On Unix, timeout/cancellation terminates the process group. Scopelet killed with
SIGKILL, as a host aborts a command, takes the command's group with it: a small
process outside of both groups waits on a pipe that closes with Scopelet, and is
gone once the capture is over. A signal also ends a wait for standard input
(`compress` then writes what it had read as it was, uncompressed, for a second
at most, and answers 130). A signal that comes while Scopelet
writes its own output ends it at once, so a reader that stopped reading without
leaving never holds it. Return codes are
preserved, with 124/130 for timeout/interruption. A stream over the capture limit keeps its
first and its last 16 MiB, cut at line ends, while the command is drained: what
it ends with says what became of it, and only the middle is lost. A line of its
own marks the place in the saved original and in whatever is shown (`[... N lines
(B bytes) left out here: ...]`, so later line labels are those of the saved
original). It ranks with the first and last lines, in a listing with what the
tool says about itself. The note that reports the incomplete capture says how many lines and
bytes are missing from which stream and after which line, the exit status is
preserved and completeness is false. Parse errors return raw references and the original command exit code. This is not a
sandbox; use the host agent's permission boundaries. Stdout/stderr retain
separate originals; their real-time interleaving is not reconstructed. Text capture
uses adaptive blocks, at most 10,000 per stream, to bound record overhead on
newline-heavy output. Descendants that retain pipes after their parent exits
receive bounded cleanup; escaped process groups may survive, but cannot hold
capture open indefinitely and the result reports incomplete drainage.

The adapters are external executable contracts. Codeindex's symbols schema 5
is checked before use; invalid spans or paths outside the repository fail.
Webindex results require extracted text and retain extraction metadata. The
native core does not require Node or those adapters; the skill launcher and
optional engines do. No external compressor runtime is vendored.

Token savings are a session-level experimental outcome. Byte reductions alone,
identical repeated blocks, or a smaller final answer cannot prove a cheaper
session. Compare equivalent tasks and preserve failed runs in the denominator.

## Automatic integration

Automatic hooks are an optional local installation, independent of skill
activation. They use the same immutable store and do not alter API requests or
conversation history. Default and caveman share the compression engine; caveman
only changes the host's concise response instruction. Off returns native calls.
Routine-edit guidance asks the agent to inspect relevant code and existing
checks, preserve intended behavior and verify the change, and, before writing
code, to reuse existing code, the standard library or installed dependencies
and make the smallest change that passes existing checks. Default asks for
1–3 short outcome/validation sentences; caveman targets 30 words with explicit
exceptions for required information and requested detail. Both end with the
recovery line `Recover: BIN expand ID --find TEXT [--regex] [--ignore-case]
(ID or last)`; with a 45-byte pinned path they fit 380 and 430 bytes. In Claude
Code a `SubagentStart` hook gives each subagent the recovery line and asks its
final report for conclusions with `file:line` evidence, without restating
commands or raw output, since that report becomes its parent's input. These
are preferences, never forced truncation or a reason to omit verification.
A hook never blocks or breaks its host: a malformed or oversized event, an
unwritable store or state, a panic (release builds abort on one) or an
unwritable stdout all answer `{}` with status 0, so the host keeps its native
output. On a panic, `run --auto` and `compress` write the captured bytes as
they were, and `run --auto` exits with the command's own code. Once a command
ran, nothing else changes that code either: a reader that closed stdout, a cache
that broke meanwhile (`run` then writes both streams as they were and the error
on stderr) or a parent that ignores SIGCHLD. Output that cannot be written (a
full disk) is an error on stderr, and status 2 where the command had 0.
`compress` passes an input over 32 MiB on; each Claude Code hook also carries a 5-second timeout, about thirty
times the slowest measured call (a 30 MB output). Host settings are merged, original bytes backed up, and only Scopelet hook
entries are removed: a group whose single command is
`SCOPELET_CONFIG_DIR=... .../scopelet hook HOST` for that host, whatever
configuration directory or binary path an earlier install wrote, so a
reinstall elsewhere replaces them instead of running every hook twice. The file is rewritten with its keys in the order they
had, at every depth, new keys after them, and with its final newline. The resolved executable is copied during installation so
hooks never trigger downloads. A package manager upgrades the `scopelet` on
the PATH, not that copy: at a Claude Code session start, when the pinned copy
running the hook is older than the first `scopelet` on the PATH, a
`systemMessage` (shown to the person, not the model) asks for `scopelet
install --agent all`. The PATH file's version is asked (`--version`, 2 s)
only when its path, size or modification time changed since the last check,
recorded in `<config>/path-binary.json`; the copy is never replaced
automatically. `doctor` reports `path_binary`, `path_binary_version` and
`pinned_outdated`, and for each host whose configuration exists its
`host_version`, the `verified_with` version its event shapes were last
verified on (Claude Code 2.1.318, Codex 0.160.0, OpenCode 2.0.0) and
`version_check` (`same`, `newer`, `older`, null when the host does not run);
a version never fails doctor. Host permission/trust mechanisms remain in force;
Codex's input-rewrite protocol requires an explicit hook `allow` decision, but
Scopelet never changes permission rules, mode, sandbox or escalation parameters.
In Codex 0.160 that decision only carries `updatedInput`: the rewritten call
then goes through Codex's normal approval and sandbox policy (only a
`PermissionRequest` hook can approve a call), so wrapping never grants a
command more than it had.

The version-1 JSON request/artifact/view contracts remain unchanged. `--output
compact` is a separate textual presentation (see [Compact format](#compact-format)),
not a JSON schema migration. Every compact view links the full dataset artifact; its
manifest maps source labels to immutable blobs. A unit is a complete JSON record
or consecutive identical text lines represented by an exact line plus a repeat
count. Source line labels remain absolute; ordered gaps and omitted-unit counts
make selection visible. Formatting prefixes and repeat markers are metadata,
never bytes claimed to occur in the source.

Uniform JSON objects first get a complete representation with shared `columns`
and positional `rows`. `record_sources` retains per-row provenance when labels
differ. Every key must exist in every row; missing fields never become null.
Values retain JSON types and exact decimal numbers. If the full representation
cannot fit, the engine selects whole records rather than clipping fields.
Text presentation preserves first/final lines, then selects diagnostic lines
before context and ordinary lines; a single oversized line is cut on a
character boundary and marked (see below). Only one view substitutes a
recovery-only envelope: an output identical to one the same conversation
context was already shown becomes a one-line repeat reference that recovers it
(see Repeat references). Every other view carries source bytes.
All originals remain available. Automatic detection of malformed JSONL falls
back to text selection and never asserts an exact aggregate.

Automatic inputs up to 2048 bytes remain unchanged (32 KiB for a recognized
file read). A JSON document (one object or array) up to 8 KiB is never shown
in part, whatever its profile: it stays unchanged unless a complete view (a
lossless table) is smaller, since a partial view cuts its string fields. Larger inputs have a 4096 byte target per stream (the recognized
command's profile target when there is one) and need both 512 bytes and 20%
savings including all metadata before replacement. Non-UTF-8 input, existing
Scopelet output and host persisted-output previews remain unchanged; those
markers are recognized only at the start of a line, where they are written, so
a source file quoting `[scopelet ` is compressed like any other text. Inputs
over 250000 lines (where the light units keep the peak resident size under
128 MB with a full 32 MiB stream) bypass automatic compression to bound
selection memory; explicit compact queries reject more than 100000 units. Byte
thresholds are not tokenizer or session savings.
The original capture limit remains 32 MiB per stream. Capture incompleteness is
reported outside the compressed view; a hook only retains bytes supplied by its
host and cannot recover an earlier truncation.

Automatic runs and Claude hooks avoid opening the store when both streams fit
the small-output threshold. Codex also bypasses the wrapper for a plain `cat` or
`nl` of a regular file whose metadata reports at most the file-read threshold
(32 KiB). Relative paths require
a known absolute working directory. Metadata only chooses whether to compress:
the native command still reads the current file and enforces host permissions.
A file growing after the check stays correct, though that read may miss savings.

`run --auto` executes once and returns stdout/stderr independently, preserving
exit status. It writes all of stdout, then all of stderr, when the command has
ended, so a caller that joins both sees them in that order and not as the command
alternated them. That order cannot be rebuilt: the two pipes carry no common
clock, a program buffers its stdout by blocks once it is not a terminal, and what
is read first from two pipes that are both full depends on the scheduler, so
any interleaving shown would be a guess presented as a fact. Nor are the streams
merged, which would change what a redirection means. A command that ends in `2>&1`
writes one stream and keeps its order, through Scopelet too. A program that cannot start answers as a shell does: 127 (not
found) or 126 (not executable, or a program for another machine) and one line on
stderr; an executable script without a `#!` line is run by `/bin/sh`, as
`execvp` does. Failed storage/compression returns captured native bytes; the
command is never rerun. Its stdin remains closed, so only noninteractive commands
belong in this path. The Codex adapter only wraps the shell subset described
below and skips recognized interactive flags. Claude's adapter
replaces only known Bash output shapes after execution, and the `content` text
of a Grep in `content` mode (compressed as search results; its
`files_with_matches` and `count` modes and unknown shapes pass through), and
keeps all other fields. The Grep shape was captured from Claude Code 2.1.296
(`tests/fixtures/claude_grep_*.json`); a live run confirmed the model receives
the replaced text. Results carrying a nonempty `persistedOutputPath` or positive
`persistedOutputSize`, or a stream that is such a preview, pass through before Claude renders its own preview, so the
host cannot truncate an already compressed view again. Failure events without
a replaceable result and unknown host/tool shapes pass through unchanged.
OpenCode has no hook protocol; a generated OpenCode 2 plugin file mutates the
`shell` tool's text result in place from the tool `execute.after` hook, under the same
thresholds, by calling the pinned binary. When OpenCode has already truncated
a shell result, the plugin compresses the whole output OpenCode saved, read
only as a regular file inside OpenCode's own shell output directory for the
project and within the input limit. Any plugin or binary failure leaves
the native output untouched, and the mode text reaches the model through the
system prompt on every step rather than through per-session hook context;
the plugin asks the binary for it when the mode file changes, not at each
step.

A Codex command is parsed in a small POSIX subset (`src/shell.rs`) that reads
the same in `sh`, `bash` and `zsh`: words may be single quoted, double quoted
without `$` or backticks inside (a backslash there only before an ordinary
character, where it stays literal: `"\d+"`), or backslash-escaped; a `~`
inside a word (`HEAD~1`) is literal; literal `NAME=value` prefixes,
`cd DIR &&`, `&&`, a final `|| true`, pipes, `2>&1` and output or errors to
`/dev/null` are accepted. Expansions (`$`, backticks, globs, a `~` starting a
word or following any `=` or `:`, braces), grouping, `;`, a lone
`&`, `|&`, `&>`, `>|`, input and
other redirections, heredocs, newlines, and words starting with `=` or `#`
leave the command native. So does what the host's shell would not run as
`/bin/sh` does: a pipeline followed by `&&`, whose status decides what comes
next and depends on `pipefail`; any pipeline when `SHELLOPTS` names that option
(one set by a startup file and not exported cannot be seen); and, when `CDPATH`
is set, a `cd` to a name it would be searched for. Every command in it must be recognized; after a pipe
only read-only filters are allowed (`grep`, `rg`, `sort` without `-o`, `uniq`,
`cut`, `tr`, `nl`, `cat`, `jq`, `sed -n` with a print-only script, `head`,
`tail` without `-f`, `wc`), and a pipeline that already ends in `head`, `tail`,
`wc` or `grep -c`/`-l`/`-q` is left alone. Prefixes are limited to display,
locale and test variables, never one that loads or runs a program (`GOOS`
and `GOARCH` do: a foreign target runs `go_$GOOS_$GOARCH_exec`). A single
command is executed from its argv; an AND-list of at most eight plain commands
is rebuilt from quoted argv in `/bin/sh`; anything else runs as the original
string through `/bin/sh -c`, so short-circuiting, pipes and the exit status
are the shell's. Interactive/background tool calls pass through when the host
exposes those flags.

## Execution, journal and recovery

The query and saved-dataset schemas remain version 1. The execution planner
recognizes JSONL filter chains ending in count/group and repository queries
starting with search. It streams those operations while retaining every source
snapshot, original scan order, exclusions and limits. JSONL parsing completes
before a result or a deferred grouping error is exposed. Other compositions use
the materialized pipeline. Searches compile once, retain record-wide `all`
semantics and preserve multiline matches (a match of blank lines alone selects
those lines; an empty one belongs to a line only when it is in it, so `^$`
selects empty lines). No index substitutes for source-hash
verification or certifies an unvisited source.

Automatic compression prepares a view before opening storage. Rejected views,
small/binary inputs and persisted previews perform no store writes; each
decision appends one line under 512 bytes to the local event journal,
`<cache>/events/YYYY-MM.jsonl` (time, host, profile, byte counts, a typed reason
`small`, `non_utf8`, `too_many_lines`, `already_compressed`, `savings`,
`persisted`, `compressed`, `repeat` or `error`, 12-character prefixes of the
artifact and original, `anchored` when relevance anchors
ranked lines up, and `program`, the bare name of the program that printed the
output: the first recognized command's, else the first command's, `other` when
it is not a plain name of at most 32 characters; `expand` adds one line with
the reference prefix and how it read the evidence: `find`, `range`, `page`,
`manifest` or `raw`). No content, argument, path or anchor term is recorded,
nothing is transmitted, writing is best effort, and `SCOPELET_EVENTS=0`
disables it. Journals written before 1.0 also carry the compact version of each
decision; they still parse. `stats --days N` summarizes compressions, bytes saved,
pass-through reasons, the share of compressions whose artifact or original was
expanded later, expansions by kind, repeats and the bytes they saved, anchored
views, compressions by program with the ten programs most often compressed
without a profile (`unprofiled_programs`), and, per profile, the same figures with
`budget_probably_tight` when more than 25% of at least four compressions were
expanded, loop notes in all and by program (see Loop notes), and
`unread_lines`, the journal lines of the window it could not read (a later
version's event, a torn write), which are in no other count. Stats
report; nothing is tuned automatically. Accepted
views save original bytes and serialize the same dataset through a bounded,
buffered hashing writer; artifact identities remain SHA-256 of the exact JSON
serialization. Automatic compression stores a schema-2 artifact that names
the original blob, so an accepted view caches the original once plus well
under a kilobyte; an explicit compact query stores its whole result as a
schema-1 artifact. A storage/compression failure returns native captured bytes.
Explicit queries still report storage errors.

`expand ID --find TEXT [--find TEXT] [--regex] [--ignore-case] [--context N]
[--source LABEL]` searches immutable original blobs, including evidence no
longer present in a filtered artifact's records. It uses literal alternatives
(regular expressions with `--regex`; a search spec's additive `ignore_case`
backs `--ignore-case`) and absolute source lines,
returns ordinary paginated JSON views, and labels the data as historical.
`--source` selects an exact artifact snapshot label; unknown labels fail.
Search conflicts with raw/manifest/range expansion. This is text-window
recovery, even for a JSON original; structured computations belong in `query`.
No local freshness check is implied by explicit recovery.

`expand` and artifact query sources resolve what a person types: a full
reference, a bare 64-character hash (an artifact before a blob), a unique
prefix of at least 8 hex characters (an ambiguous one fails with the number of
candidates), or `last`. Each accepted automatic compression atomically
records its artifact in `<cache>/last` and, with the program's bare name and the
time, in `<cache>/last-runs/KEY` for each conversation the process belongs to:
the one its hook event or `run --session` names, and those whose id the host
puts in the environment of its commands (`CLAUDE_CODE_SESSION_ID`,
`CODEX_THREAD_ID`, `CODEX_SESSION_ID`). `KEY` is the first 16 hex characters of
the id's hash, or `none`. `last` is then the latest view of the conversation that
asks, its subagents included: a host gives the commands of a subagent the id of
its session and no other, so nothing tells whose of them asks, and a view is
named by its own ID where several work at once. When the conversation is unknown, or has recorded none, it is the latest of the cache.
Since that one may be a parallel session's, every answer about `last` starts its
`notes` (stderr with `--raw`) with the run it read, its program and age, and
whether it is of this session: an empty search of another run never looks like a
complete answer about this one. A query whose source is `last` resolves it once
and says the same: first in the `notes` of its JSON view, on a line above a
compact one, within the budget. A blob is paged by lines: when the requested lines do not fit,
the view holds the first lines that do and `next_start`; only a single line
larger than the budget remains a `blocked_record`. `--offset` pages records
and conflicts with a line range instead of being ignored. Marking an item as
used is best effort, so a read-only cache stays readable.

Blob range recovery verifies the original's bytes, then finds the lines asked
for in one pass over its newlines. Versions up to 1.2.6 cached every line's
offset under `line-index-v1/`; validating a cached index read every newline
anyway, so it cost more than it saved. Those files are no longer read or
written, and cleanup removes them, preserving foreign files.

The shared command classifier recognizes builds, tests and checks (`cargo test|check|clippy|build|nextest|doc`,
`cargo fmt --check`, `pytest`, `python -m pytest|unittest|mypy`, Python scripts,
`npm`/`pnpm`/`yarn` test/build/lint/typecheck, `bun test`, `make
test|check|build|lint`, `go test|build|vet`, `ruff`, `mypy`, Gradle/Maven/.NET
test or build, `node --test`, and `jest`, `vitest run`, `tsc`, `eslint`,
`prettier --check` or `playwright test` through `npx` (also `-y`), `bunx`,
`yarn`, `pnpm exec` or
`uv run` (after uv's own options, and `python -m pytest|unittest|mypy` too));
package installs (`npm`/`pnpm`/`yarn`/`bun` `install|i|ci|add`, `pip install`,
`python -m pip install`, `uv sync`, `uv pip install`, `brew install|upgrade`,
`bundle install`); searches and listings (`rg`, `grep`, `find` without
`-delete`/`-exec`/`-ok`/`-fprint`, `ls -R`, `tree` without `-o`, `git
ls-files`); Git `diff`, `log` (with
`-p`), `show`, `status`, `blame` and `grep` with no option before the
subcommand other than `--no-pager` or `-C DIR` (`-c` can name a program) and
none that pages, runs a program or writes a file (`--paginate`, `--ext-diff`,
`--textconv`, `--output`, `grep -O`; an abbreviated long option, such as
`--out=F` or `tail --fol`, counts as every option it could shorten, and
`rg --pre`/`--hostname-bin`/`-z` run a program too); `gh pr diff` with the
Git profile;
logs (`docker
logs`/`kubectl logs` without `-f`, `jq` on a file, `gh run view` of a named
run or job with `--log` or `--log-failed`; without a run it opens a picker,
and `--web` is never recognized); and file reads (`cat`,
`nl`, `head`/`tail` without `-f`, print-only `sed -n`). Scopelet itself and
`rtk` are recognized by the program they run, not by a substring; `$SCOPELET_BIN`
is Scopelet.
Each recognized command has a profile that sets its byte target: 4 KiB for
tests, 8 KiB for searches, Git and logs, 16 KiB for file reads and 2 KiB for
installs. A file read also stays exact up to 32 KiB, and it is not ranked by diagnostic
words (a string saying `error` in source code is not an outcome). Hooks take
the profile from the parsed command (Codex passes `run --auto --profile`;
Claude Code and OpenCode classify the command after the fact). Classifying
after the fact chooses a profile only, so it also reads lines the execution
grammar rejects: it splits them on `;`, `&&`, `||`, `|` and newlines outside
quotes, drops redirections, leading assignments and the reserved words that
open a compound command (`do`, `then`, `else`, `elif`, `if`, `while`,
`until`, `!`, `{`, `time`), skips loop and case headers and closing words
(`for …`, `select …`, `case …`, the pattern of each arm, `done`, `fi`, `esac`,
`}`), and takes the
first recognized command (`for f in a b; do cat "$f"; done` reads files), where `cat` of several files or with `-n`/`-b`/`-s`/`-v`
and `nl` with its numbering options also read files (`sed -n 1,80p a; sed -n
1,80p b`, `cat a b`, `nl -ba f | sed -n 40,90p`). Claude Code's hook also
reads its stdout as a file read when it is, byte for byte, regular files the
command line names (outside programs and options), in order: whatever reads
them (`awk 1 a b`, `echo a b | xargs cat`), and with trailing whitespace the
host trimmed. Names resolve against the event's absolute `cwd` and any `cd`
before them; sizes are compared before a file is read, at most 64 files are
listed, and a mismatch keeps the command's profile. When at least two such
files are too large to show whole, the view keeps whole files in command order
while they fit, then the first lines of the first one left out: each block is
`name:1-K` with its lines indented by one space, and every line left out is
named `name:A-B omitted`; no line is shown without its file. Codex's grammar and what it
wraps are unchanged. The shell grammar and permission envelope remain in
force. Watch/debug/interactive forms (`--watch`, `--watchAll`, `--watch-path`,
`tsc -w` in any case, `ruff -w`, Gradle's `--continuous`/`-t`, pytest's
`-f`/`--looponfail`, `go test -fuzz` without `-fuzztime`, `playwright test
--ui`/`--ui-port`/`--ui-host`/`--debug`, `--pdb`, pytest's `--trace`,
`--debug-jvm`, `-Dmaven.surefire.debug`, `--interactive`; `-f` in a cluster such as `pytest -xf` too, `--watch=false`
too since Node keeps watching with it, Jest's `--watchAll=false` not),
applications that are run (a Python script that serves, `manage.py runserver`
or `server.py`, `dotnet` other than `test` and `build`, Gradle and
Maven with a `run`, `bootRun` or `dev` task) and unrecognized syntax stay
native. Every eligible command executes once; stdout/stderr and process status
remain independent of presentation.

## Compact format

Hooks, `run --auto`, `compress` and `--output compact` write one format. The
query and saved-dataset schemas remain version 1.

**Header.** One line and no footer: `[scopelet v5 ID complete]`, or
`[scopelet v5 ID omitted=N abridged=M; gaps are not absence]`, with
` scan_complete=false` after the ID only when the scan was incomplete. `ID` is
the first 12 hex characters of the artifact hash; `expand` resolves it like any
unique prefix and fails, naming the count, when two cached items share it.
`omitted` counts units left out; `abridged` counts units shown in part: a line
cut behind `text_truncated`, a `similar=N` group (its members differ from the
line shown; an exact `repeat=N` hides nothing), or a record shown without some
of its fields, and values that a repeated JSON key replaced. A view is
`complete` only when both are zero. JSON that repeats a key in an object parses
to its last value alone: an automatic view shows such an output as text, line
by line, and a query, whose format is declared, counts the others in
`skipped.repeated_keys` and is not `scan_complete`. The recovery
syntax is not repeated in every view: the session guidance (`SessionStart`,
again after a compaction, `SubagentStart`, OpenCode's system prompt) carries
it. Budgets reserve the widest header the view can emit, at its real size. A
line starting with `[scopelet ` still marks an output as already compressed,
whatever version wrote it.

**Labels.** A view whose every record is the one `input` text labels units by
line alone: `12 text`, `4-6 repeat=3 text`, `4 similar=480 last=492 text`,
`1-3` above a range block's indented lines, `1-9 file=src/a.rs more=2` for a
search block and `9-95 file=Cargo.lock changed=+43/-3 omitted` for a collapsed
diff. A label still starts every line that is not indented, so a line's own
text never reads as a label. Multi-source views (repository queries, `run
--output compact`) keep `source:` labels. Selection measures each unit as it is
written, so the view is rendered once per refill pass.

**Display copies.** Text units are built from a display copy of each source
line: terminal control sequences (CSI, OSC and two-byte escapes) are removed
and only the last carriage-return segment of a rewritten line is kept, after
the overwritten ones that carry a diagnostic (one per template, each followed
by `␍`, errors first and 512 bytes at most, so the last state stays in view): an error printed under a progress bar is off the screen, not
unsaid. A line whose other segments differ from the one shown counts as
abridged. The copy
never changes the number of lines, so labels stay absolute. `expand --find`
searches the original bytes, and each line without its control sequences too,
so text copied from a view is found; it returns the source line as it was. In a
JSON or JSONL original without any such match it searches the records as a view
prints them (compact, keys sorted, numbers as serialized: `"id":70,"name":"a"`,
`1e+400`; the last value of a repeated key) and returns the source lines that
hold what matched. That copy takes many times the original's size, so in an
original over 4 MiB only the lines that are JSON are searched so, a few at a
time, and a document over 4 MiB as it is written only. A single line larger than the budget is cut
on a character boundary behind `text_truncated bytes=N`, where N is the
original line length without its terminator, so a giant line does not force
the whole stream through unchanged. JSON records are never split; when no
whole record of an automatically compressed JSON document fits (one large
object), its source lines are selected instead, with absolute labels into the
same original, rather than passing the document through.

**Folding.** Repetitions fold wherever they occur. `a-b repeat=N` (N = b−a+1)
is a contiguous run of one text; `a repeat=N last=b` (N < b−a+1) is the same
text at N dispersed lines, shown at its first occurrence; `a similar=N last=b`
groups N lines that share a template after masking digit runs, decimal
numbers and measurements with a unit (`12.4s`, `42ms`, `1.2KiB`, `37%`), UUIDs,
`0x` addresses, hex runs of seven or more characters that contain a digit, and
whitespace runs. Only lines without a diagnostic fold by template: diagnostics
fold by their text with timestamps masked, so a flood of one error differing
only by its time folds while counters and identifiers in an error stay
visible. A record whose text fits the budget with one indent byte per line and
a few labels folds identical lines only: the numbers that tell similar lines
apart are often the evidence, and showing them costs no more than the budget
already allows. An explicit compact query does the same when all its texts fit
together. In a text that does not fit, a number that takes at most eight
values over ten or more lines of one template is a state, not a counter (a
status, an exit code, a ready flag). Lines where it has a value that at most a
tenth of them have leave the group, and so do all those without the usual value
when at least half of the lines have that one or the number takes three values
at most (eighty-six `status 1` among six hundred lines are not what `status 0`
speaks for). More than three values, and than a quarter of the lines, are a
state only around one that at least half of the lines have. There is one group
per value and at most eight per
template, which rank right after a failure's detail, the rarest first and a
quarter of the budget at most, so nine hundred `200` never stand for the one
`500` and no number of them hides why a test failed. Times, measurements and counters inside a name do not
count, and a file read or an install keeps its own ranking. When at least 90% of a record's lines (20 or more) sit in
folded groups, its remaining singletons are promoted ahead of context, because
the rare line among noise is usually the evidence being looked for. All of
these markers are metadata, never bytes claimed to occur in the source.

A trivial line has at most three visible characters and no diagnostic (`}`,
a blank line, a `|` gutter, an `rg` `--` separator). When the nearest
nontrivial line on either side is shown in place (it is not folded into an
earlier occurrence), the trivial line is glued: it never joins a distant
copy, folds only with contiguous identical neighbours, and ranks with the
lower priority of its in-place neighbours. It is therefore shown when the
lines it separates are, so a read of source code keeps its braces and blank
lines inside range blocks. A trivial line between lines shown elsewhere has
nothing to hold together and folds by exact text like any other line; it is
never promoted as the rare line of a mostly folded record. Glue reaches three
lines, the context Git shows around a change.

**Ranking.** Units rank in five tiers: the first and last line of a record; the
first occurrence of each strong diagnostic template (`error`, `failed`,
`panic`, `exception`, `traceback`, `fatal`, `npm ERR!`, `FAILED`, Go's
`--- FAIL`, `✗`, `✖`, error and exception type names such as `TypeError` or
`NullPointerException`, test summaries and the like, and what tools print for a
failure without any such word: `Segmentation fault`, `undefined reference`,
`command not found`, `No such file or directory`, `Permission denied`, `exit
code 3`, `3 failures`, `CrashLoopBackOff`, `ECONNREFUSED`, `CONFLICT (`, `not
ok`, a plan's `will be destroyed`; a count or code of 0 is none; these phrases
rank here only when nothing says it explicitly, and else after the next tier, so
an explicit error keeps its context; they take a quarter of the budget at most,
and past eight lines with one phrase only the first and the last rank here, for
each program when up to four printed them: one hundred and fifty `No such file
or directory` are one fact beside one compiler error); repeated strong
diagnostics, the first occurrence of each weak template (`warning`, `warn`,
`deprecated`) and singleton lines of a mostly folded record; context (three
lines before and eight after a strong diagnostic, stack frames of JavaScript,
Python, Java and Go, rustc's `-->` locations, the head three and tail five
lines) and lines with a word that only hints at a failure (`Connection reset by
peer`, `Bad credentials`, `Module not found`), which prose uses too: they go
before ordinary lines, below every diagnostic and its detail, and limit
nothing, with the same quarter of the budget and the same rule for many of one
kind; then ordinary lines. A vocabulary word inside a name does not count:
a match within a whitespace-delimited token that contains `/` or `::`, or
ends with a file extension, is a path or an identifier (`src/error.rs`,
`Error::new`, `failure.py`), not an outcome. Nor does a count of none (`0
failed`, `0 errors`, `errors: 0`, `failed=0`): a line with no other word of the
vocabulary folds by template, where its numbers speak, and the first of its
template ranks with the weak ones, so six hundred suites with `0 failed` never
hide the one with `3 failed`. Fewer than 32 such lines of one template, too few
for every rare number to be told from the usual one, are all shown (an Ansible
recap where one host of five has `unreachable=2 failed=0`). A number that names
something (`job 0 failed`, `12:0 error`, `KeyError: 0`) counts nothing and
leaves the word its meaning, and so does one that may be the value of the label
before it: in `warnings=0 errors=4` or `warnings: 0 errors: 4` the zero is the
warnings'. Where the punctuation allows both readings (`warnings 0 errors 4`)
the line stays a diagnostic: a line too many is cheap, a hidden failure is not.
Each tier is filled alternately
from the head and the tail so the final summary survives a flood of early
diagnostics. When the view carries evidence ranked above context (the second
and third tiers: diagnostics, their located frames, and the rare lines of a
mostly folded record, but not lines lifted by an anchor or a phrase alone) and cannot show
every ordinary line anyway, ordinary lines stop at a quarter of the available
budget, so the view ends where the evidence does; an ordinary listing with
none of it still fills the budget. Small repetitions inside a diagnostic's context stay
in source order; massive repetition (eight lines or more) folds wherever it
is. Vocabulary words match without regard to case on ASCII word boundaries,
but anchored markers (`FAIL`, `FAILED`, `FATAL`, pytest's `E` prefix) and type
names must keep their capitals, so an ordinary line beginning with `e ` is not
a diagnostic. Diagnostics in JSON string values rank by the same vocabulary
and veto. The output is restored to source order.

A stack frame or location that is not folded ranks with the diagnostic it
locates, among the first diagnostics, when the nearest nontrivial line above
it, within three lines, is the first diagnostic of its template: rustc's `--> file:line:col` under its `error[...]` line, a trace's
first frame under its exception. Such a line never folds with other locations by
template, those of the warnings in the same file included, nor into the same
location named earlier by a warning: it is shown where the error is. Ranked with context, the error's location
was lost among the locations of a flood of warnings, each with its own
`-->`: a build of 2,000 warnings and one error kept the error and dropped
where it was. The rule does not chain, so a Java or Python trace lifts one
frame and the others stay context.

Three or more selected consecutive plain lines are shown as one range block:
`a-b` on its own line, then each line prefixed by a single space, so line a+k
is the k-th indented line. The label bytes this saves are spent on further
evidence when it fits. A block header carries no `repeat=`, which
distinguishes it from a contiguous run.

**Diffs.** A record containing a unified diff (`diff --git`, or `---` then
`+++` then `@@`) is read by role. Lines inside it are never diagnostics: code
that mentions `error` is a change. File headers (`diff --git`, the `---`/`+++`
pair of a plain diff, and `git log -p`'s `commit <hash>`) never fold by
template, only with identical text, and rank as context does. Changed lines
and commit messages fold only with identical text; a distinct one ranks with
context, one repeated across files or commits below it. Context lines are glued
like trivial lines. A hunk header glues to the first change below it however
much context lies between (Git's default three lines put it four lines away)
and ranks with that change, so a hunk is shown with the change it locates; a
file header ends what can glue and metadata lines (`index`, modes, renames,
`Author:`, `Date:`) are transparent to it. A `diff --git` file that is a
lockfile (`Cargo.lock`, `package-lock.json`, `yarn.lock`, `pnpm-lock.yaml`,
`poetry.lock`, `uv.lock`, `go.sum`, `Gemfile.lock`, `composer.lock`) or a
minified or map file (`*.min.js`, `*.min.css`, `*.map`) becomes one line,
`a-b file=PATH changed=+A/-D omitted`; its lines lose change protection and
count as omitted. When several commits of a `git log -p` change it, one line
counts them all: `a repeat=n last=b file=PATH changed=+A/-D omitted`, with the
sums of their changes. One whose hunks mark no line as added or removed
(`--word-diff`) is shown as it is: there is no count to give. A hunk holds the lines its `@@` header announces: what follows
them, whatever its indentation, was printed by another command and is neither
part of the diff nor hidden with a lockfile's. One that holds fewer (a diff cut
by `head`, then another command's output) ends before a line that reports a
failure and after its last change and three lines of context, or right after that
change in a lockfile's when more than three lines follow it. In a diff of several files with no commit headers, each tier
fills in order of the files' change density (changed lines per line of their
section), densest first; `git log -p` keeps head and tail alternation.

**Repeat references (Claude Code).** Each conversation context (the session,
and each subagent separately, by `agent_id`) keeps a private state under
`<config>/sessions/`: the mode it was told, 16-character hash prefixes of at
most 512 outputs it was shown (oldest forgotten first), and its prompt anchors.
Hooks of one context run side by side when tool calls are made in parallel, and
none erases what another remembered: only the hook that has an advisory lock on
the directory writes a state. One that does not get it (at once when it only
remembers an output, within 100 ms when its answer depends on the state) leaves
its change as a file of its own under `<config>/sessions/pending/`, then tries
the lock once more; a hook looks for such files each time it releases the lock,
so the last one at work takes them all in. Until then, and when a hook is held
up or dies, reading a state adds the changes that wait for it, so nothing is
lost and nothing blocks (the system releases the lock of a dead process). On a
filesystem without locks the state is written as if the lock were free, and
hooks that run at the same instant can then erase each other's change. An age
cleanup also removes the changes of that age.
A Bash stream or Grep content over 2048 bytes (even a file read) whose hash is
in that state is replaced by `[scopelet v5 ID repeat: identical to output
already shown in this conversation (N lines)]`; its original and artifact are
stored as a view's would be (the same bytes give the same artifact), so it is
recoverable even when the first occurrence passed through raw. Every other
output is remembered once shown, as a view or raw; a host persisted preview is
neither replaced nor remembered. A `SessionStart` with source `compact` or
`clear` forgets what was shown (a clear also drops the anchors). Only exact
identity counts: two runs that differ in a timing or a thread id are two
outputs. Codex and OpenCode get no repeat references. Codex does signal a
compaction (`SessionStart` with source `compact`, before the next model
request; the hook clears its state on it as above), but its hook rewrites a
command before it runs and never sees the output. OpenCode's plugin passes no
compaction on. Where the state directory cannot be written there are no repeat
references either, since a compaction could not be recorded, and one that cannot
be recorded drops the state. A repeat is journaled with the bytes it saved. An earlier
bare-mode marker is read as that mode.

**Loop notes (Claude Code).** A turn runs from one prompt to the next; a
`SessionStart` also starts one. When a Bash command reports the same failure
for the third time in a turn, the hook adds one `additionalContext` note,
at most once per turn: `Scopelet: the same failure (PROGRAM: LABEL) appeared N
times this turn. Re-running will not change it: re-read the failing
expectation and test a different hypothesis before editing again.` It
mirrors what the agent did, never stops or blocks anything, and leaves the
tool output exactly as it would be without it. A failure is what the output
reports: the cargo, pytest, jest, vitest and go test failures the test views
name, plus lines that report one where compilers and runners write them
(`error: `, `error[E0308]: `, `error TS2345:`, `FAIL`, `FAILED`, `--- FAIL:`,
an exception type opening a line, pytest's `E   `, `npm ERR!`), read on the
display copy and masked by template, so timings, counters and addresses do
not make a new failure while a different failing test or message does. A
passing run, whose summaries count `0 failed`, has no failure, and the errors
its tests print are not read as one, unless the command itself failed and no
failed test is named: then something else failed it (a coverage threshold, an
error outside every test), and those lines are where it says so. Failures are
keyed by program and counted in the context's private state (at most 32 per
turn). A subagent's context starts one turn at its `SubagentStart` and keeps
it for its whole life, since a subagent works on one task and gets no prompt
of its own: it gets at most one note. Claude Code reports a Bash call that exits non-zero as
`PostToolUseFailure`, whose `error` text carries the output after `Exit code
N` and allows no replacement, so that event is installed (matcher `Bash`) to
count and note only: such an output is not compressed. The shape was captured
from Claude Code 2.1.318 (`tests/fixtures/claude_bash_failure.json`); a live
run confirmed the model receives the note on the third failure. A call that exits 0 counts only for a
build, test or check, such as one piped through `tail`; a file read, search or
log is never counted. The journal records the note's program and profile
(`kind: loop`), never its text; `stats` reports `loop_notes` and
`loop_notes_by_program`. `SCOPELET_LOOPGUARD=0` and mode off disable it.
This is the deterministic part of a failure-loop guard: no model judges the
turn. Codex and OpenCode get no note: on Codex only `PreToolUse` is installed,
which runs before the output exists (its `PostToolUse` could add context but not
replace the output with a view), and OpenCode's plugin has no such channel.

**Relevance anchors.** On `UserPromptSubmit`, the prompt's quoted text, paths
and file names, snake_case and CamelCase identifiers and error codes (3 to 64
bytes; the last 32 of a prompt, since the request often follows what was
pasted, and of the context) are stored in the context's private state,
never in the journal. Bare numbers (lines, counts, years) and tool call ids
(`toolu_...`) match lines by accident and are never terms, even ones an earlier
version stored; a prompt the host generates (`<task-notification>`) adds none.
A tool call adds the terms its command names: the literal pattern of `rg`,
`grep` or `git grep`, also written behind its option (`-e'fix|chore'`; a regular expression with operators names nothing; `|`
branches split), and the filter of `cargo test NAME`, `pytest -k`, `jest -t`
or `go test -run`; a subagent also gets its session's prompt terms. Codex
passes its context key to the wrapped run (`run --auto --session KEY`);
OpenCode passes its session ID (its plugin sends no prompt event, so only
command terms apply there). A term found on more than half of an output's lines singles
nothing out and is ignored for that output. A unit containing a remaining term
ranks with first diagnostics while anchored units fit a third of the budget. A
unit lifted by an anchor alone is relevant, not a diagnostic: it never caps
ordinary lines at a quarter of the budget, as a real diagnostic does. File
reads take anchors too. The view depends on the anchors; the artifact does not.

**Tests.** A view of the tests profile whose output contains recognized
failures gets a metadata line below the header: `failed=N: name (file:line),
...`, at most five entries then `+M`. N is the runner's own count when it
printed one (`test result: FAILED. 2 passed; 1 failed`, `1 failed, 4 passed in
0.3s`, jest's and vitest's `Tests` line), and a run it counts no failure in
names none: a passing test's output comes in the same shapes (`cargo test --
--show-output` prints a `---- name stdout ----` block for each, a log line reads
`ERROR app.db - ...`, jest titles a deprecation `●`). Totals come in a test's
output as well, when it runs another suite or checks a parser of such lines, and
from the command after. A run without a header has them too (`pytest -q`),
and unittest's `Ran N tests` then `OK` counts none. So when they count no failure below what only a failed
run prints (a `FAILED` test or a block under `failures:`, pytest's summary, a
file jest marks `FAIL`, vitest's `Failed` rule, Go's `FAIL`), the failure is
trusted and the totals are taken for another run's; so is a cargo result that
lists failures without the one above it. A name needs
evidence: cargo's own list or its `failures:` section, pytest's summary (or a
test ID where its heading was cut off), a file jest marks `FAIL`, vitest's
`Failed` rule, a Go package whose line is not `ok`. Recognized: cargo test (`---- name stdout
----` and its panic location), pytest (`FAILED`/`ERROR` summary lines and the
deepest `file.py:N:` of their section), jest and vitest (`●` or `FAIL file >
name` titles and their first frame outside `node_modules`) and go test (`---
FAIL:`, or a test that panicked, with its log line or the deepest frame
outside the Go toolchain, whose directory is read from the panic's own frames,
so that the standard library is part of it wherever it is installed; a test that
then prints `--- PASS` did not panic, a program it ran did; under `-v` a log line belongs to the test named by
the `=== RUN`, `=== CONT` or `=== NAME` line above it and to the tests that
one is nested in, since parallel tests interleave, and without `-v` to the
`--- FAIL` line above it and to that test's parents; the first such line is
taken, a log and an assertion being written alike). An unrecognized format gets no line. Failures of one name in two test binaries,
files or packages are two failures, and so are a pytest test that fails and the
error of its teardown, which pytest counts apart, each located in its own
section; a location that could be another
test's is left out. A cargo run
over two or more test binaries also gets `totals runs=N passed=P failed=F
ignored=I (every test result line, omitted ones included)`, summed from every
`test result:` line, since a view rarely has room for all of them and summing
the ones shown gives a wrong count. The `test result:` lines themselves
never fold by template and rank before ordinary lines, so the results in view add
up to the totals whenever they fit; one that failed ranks with first diagnostics,
the others behind every diagnostic and its detail, since those of three hundred
binaries fill any budget: when they did not, live sessions trusted
their own partial sum over the line, and the 14 tokens of the parenthesis
are worth keeping. Both lines are computed from the output and never claimed
to occur in it; together they take at most a quarter of the budget, and one
that does not fit is left out.

**Search results.** In the search profile, two or more consecutive selected
lines of one file in `path:N:text` / `path-N-text` form (`grep -n`, `rg -n`,
with context) are shown as `a-b file=PATH` then each line without its `PATH:`
or `PATH-` prefix, line a+k being the k-th. The path is metadata, the rest of
each line source bytes. Each file's first and last match, its anchored matches
and then its earliest, up to five, rank before any file's other matches,
whatever words these hold, which fill only leftover budget; a file's first block counts its matches not shown
as `more=N`, those a `similar=N` line of another file stands for being shown. A line the search prints about itself (`grep: keys: Permission
denied`, `rg: ...`, `find: ...`) says that matches may be missing: it ranks with the
first and last lines, even among matches that are all diagnostics (a search for
`error`), a few standing for many of one kind and within a quarter of the
budget. A range block never runs from one file into the next. A context
line belongs to a file only when a match of the search names that file, and a
time of day (`2026-12-01 07:00:12`) is not a `path:N:`: a log line stays whole.

**Listings.** A `find`, `git ls-files`, `ls -R` or `tree` listing too long to
show whole summarizes each directory of more than eight entries as `DIR/
files=N ext=E:n,...` (four extensions, then `+K`) before its first entry, and
shows only its first and last entries; smaller directories stay whole. Where the
budget cuts it, what the tool prints about itself (`find: ...: Permission
denied`) and the last line (`tree`'s total) are still shown behind the cut, in a
quarter of the budget, or in what the entries leave. A listing that fits is not folded, whatever directories it names. Lines half of
which hold a colon (`rg` without `-n`) are matches, not a listing.

**Installs.** The install profile (2 KiB) shows diagnostics, their context, the
first and last lines and any closing summary (`added N packages`,
`Successfully installed`, `Resolved N packages in`, `Bundle complete`, `Done
in`...), never ordinary progress.

**Tables.** Uniform JSON objects first get a complete table; if it cannot fit,
whole rows are selected by the ranking above, warnings below errors, each tier
filled from both ends. Columns require identical keys
across every row, including missing/null distinctions: no missing field
becomes null and decimals stay exact. Columns identical in every record are
named once under `constant`. A table whose cells and constants are all
scalars, and whose records' sources are `input` or follow from their index
(`input#record=I`), is written `table COLUMNS rows=N` (complete) or `table
COLUMNS rows=N/TOTAL indices=RANGES` (partial; zero-based positions, `a-b` for
three or more consecutive indices), then `constant KEY=VALUE,...` and one CSV
row per record. Numbers, booleans and null are written as JSON writes them, so
digits are exact; a string is bare unless it is empty, edged by whitespace,
holds `,`, `"`, `=`, `\` or a control character, starts with `[` or `{`, or
spells a number, a boolean or null, in which case it is a JSON string. A table
with a nested cell, or with other record sources, is a JSON line, `table
{"columns":[...],"constant":{...},"indices":[...],"record_sources":[...],
"rows":[...],"total_records":N}`, the indices and total only when partial and
the sources only when labels differ. Which rows a table shows is decided on
its JSON form, which the CSV form never exceeds. A partial table is not an
aggregate and never establishes absence.

An object whose array of same-keyed objects holds more than 80% of its bytes
(`kubectl -o json`'s `items`) is shown, when every row fits, as `envelope
{...}` (its other fields) and `table=/POINTER COLUMNS rows=N` with its rows.
Minified JSON whose records are too large to select whole (a quarter of the
budget or more, such as `gh api` responses) is shown as a table of the short
scalar fields every object has, one link column kept (`html_url`, else `url`),
every other field of any object named under `omitted_columns` (an envelope
keeps its scalars and names its nested fields as `omitted_fields`), and as
many rows as fit, rows carrying a diagnostic or an anchor first; the rows shown
count as abridged and the others as omitted. Pretty-printed JSON keeps the line
view, whose folding keeps rare values visible.

### History

Before 1.0, `--compact-version` and `SCOPELET_COMPACT_VERSION` selected among
five formats. Compact-v1 framed a view with an artifact header and a footer;
v2 added partial JSON tables and distinct-diagnostic selection, and became the
default after a bounded live rollout; v3 introduced display copies, folding,
tiers, range blocks, command profiles and schema-2 artifacts; v4 the one-line
header with a 16-character ID, repeat references, relevance anchors, test
action lines and the search, listing, diff, install and JSON shapes above; v5
the 12-character header without recovery syntax, bare labels and CSV tables,
6.1% fewer view tokens than v4 at the same selection, plus two opt-in rules
(`artifacts`, folding build and dependency directories in every listing, and
`outline`, ranking a large file's definitions first) that a paired live
campaign found either costing calls or bringing nothing. 1.0 keeps v4's
selection written with v5's grammar, and the `-->` rule above. Views written
by any earlier version stay recognized as already compressed, and their
artifacts, schema 1 or 2, with 16- or 12-character IDs, stay readable by
`expand` and as query sources.
