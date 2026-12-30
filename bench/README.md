# Benchmarks

| Probe | Question | Calls a model | Report |
|---|---|---|---|
| `content.py` | Does the view keep the facts? | no | `results/content.json`, every release |
| `performance.py` | How fast, how much memory? | no | `results/performance.json`, every release |
| `tokens.py` | What does a view cost in tokens, against the raw output and a reference binary? | token counting only (free) | `results/tokens*.json` |
| `live.py` | Does a session cost less per successful task? | yes, billed | `results/live-*.json` |
| `nap.py` | Does a view change the agent's next action? | yes, billed | `results/nap-*.json` |

The two offline probes measure the binary that ships on every release, need no
API key and never talk to the network. The other three refuse to run without
`--live` and read a key only from `ANTHROPIC_API_KEY` (or a Claude Code login
for `live.py`). Every probe refuses to overwrite an existing output: completed
evidence is never replaced in place, and a failed measurement stays in its
report with its error, never as zero.

Scopelet 1.0 has one compact format: compact-v4's selection written with
compact-v5's labels, short header and CSV tables, the error-location rule on
top. The probes compare the binary under test with the raw output and, where
it matters, with a reference binary such as the 0.11.1 release, whose default
was compact-v4; there are no version or grammar switches left to measure.

The reports of 16 October 2026 (`live-20261016-*.json`, `nap-20261016.json`,
`tokens.json`) are kept as they were: they measured the 0.10.0 and 0.11.0
binaries, still selectable by version then, and name each binary by hash
(`bfd3db2f62e3…` for the cost-per-success campaign and its NAP replay,
`36d3d332a060…` for the v4/v5 pairing, `45225dac4122…` for the token probe).
In short: on the twelve live tasks every arm answered every task, and no
arm's cost per successful task differed from compact-v4's beyond noise,
Scopelet off included; compact-v5 showed 6.1% fewer view tokens than v4 on the
0.10.0 fixtures; every compressed view changed the next action on 5 of 8
replayed steps. The details are below.

The current live campaign is `live-20261105-124-haiku.json`: 1.2.4 against
no Scopelet over six rounds, in sessions that search like a default Claude
Code session. Every one of the 192 sessions was right, and a session with
Scopelet cost 9.2% less on average, the 95% interval below zero; see
[1.2.4 against no Scopelet](#124-against-no-scopelet-six-rounds-november-2026).
The current token count (`tokens-20261105-124.json`, the 1.2.4 release) finds
views 92.6% smaller in tokens than the raw outputs on 26 cases, exactly as in
1.0, and the current replay (`nap-20261105-124.json`) finds the view keeps the
agent's exact next action on 57% of draws, against 95% for raw output: where a
view leaves the answer out, the agent makes one verifying call first, or the
same call with a different pattern.

The 1.0 campaign (`*-20261016-single*.json`) measured the single format
(binary `ba3eb754e660…`) against the 0.11.1 release (`c4432301dec7…`, compact-v4
by default); see [1.0: one format against 0.11.1](#10-one-format-against-0111).

Earlier live-agent campaigns (Codex Luna, Claude Haiku and Fable pilots against
Caveman, Ponytail, RTK and Headroom, on Scopelet 0.1.x–0.3.x with the manual
skill) were removed once the engine, the default presentation and the
installation model had all changed. Their numbers described binaries that no
longer exist. Whole-session token accounting depends on the host, the model and
the task; measure your own setup before quoting a percentage.

## Content: does the view keep the facts?

`content.py` runs `scopelet compress` on eight realistic outputs: a 136 KB
progress log with two diagnostics at the end, a retry loop hiding one fatal
error, the same log with CRLF endings, a receipt buried in the middle, a
1000-row JSON array, a 1000-row JSONL stream, a 12 KB single line and a 32-byte
output. It adds the real tool outputs in `fixtures/` (cargo, tsc, pytest, go,
Java, Jest, ESLint, Git diffs and logs, kubectl and gh JSON, a service log, rg
with context and two Rust sources), described by `fixtures/manifest.json`:
facts that must be visible, a minimum reduction (`null` means the output must
pass through), and pending facts that a planned change should reveal, which
are reported but not enforced. Each real output is compressed with its
manifest profile (`--profile`), as the hooks would. `tests/content_gate.rs`
reads the same files.
For every fixture it records bytes in and out, cold and warm timings,
whether every fact is visible in the view, and whether the original bytes come
back through the artifact manifest and source blob. It exits non-zero when a
fact or a byte is lost.

```sh
cargo build --release --locked
python3 bench/content.py --scopelet target/release/scopelet --out bench/runs/content
```

`tests/content_gate.rs` mirrors the same fixtures byte for byte and pins them to
the SHA-256 values recorded in `bench/results/content.json`, so a compressor
change that silently drops a diagnostic fails `cargo test`. The README
reduction table is checked against the binary by `scripts/check_readme.py`.

## Performance: how fast, how much memory?

`performance.py` measures one or more binaries on the same synthetic workloads:
a 3 MB log, a 12,000-row JSONL table, an aggregate query over it, a 400-file
repository search, a paged recovery from a stored original and, with
`--stress`, a stream just under the 32 MiB capture limit. Each case runs with a
cold application cache and a warm one, five warmups and thirty measured
repetitions by default. Wall time and peak resident size come from
`/usr/bin/time`. The OS page cache is not flushed.

```sh
python3 bench/performance.py --binary release=target/release/scopelet --stress \
  --out bench/runs/performance
```

To compare a candidate against a released build, pass two arms. They alternate
order every repetition, and every arm must produce identical bytes on every
case: a candidate that changes the output fails the run instead of looking
faster.

```sh
python3 bench/performance.py --binary released=/path/to/scopelet-0.5.0 \
  --binary candidate=target/release/scopelet --stress --out bench/runs/candidate
```

## Publishing a release's figures

`publish.py` runs both probes on one binary, replaces the two offline reports
under `bench/results/` (`content.json`, `performance.json`) with fresh ones and
rewrites the README speed table between its `speed-table` markers. Only the
shipped version's offline numbers are kept: an older version's are replaced,
not archived. The live, token and next-action reports beside them name the
binary they measured and are left in place.

The release workflow runs it on the macOS arm64 runner against the versioned
release binary, and the release commit carries the two reports and the README
table it produced. Every published version therefore ships with its own
figures, measured on the same class of machine each time. Run it locally to
preview a change; the numbers that count are the release's.

```sh
cargo build --release --locked
python3 bench/publish.py --scopelet target/release/scopelet
python3 -m unittest discover -s bench -p 'test_*.py'
```

Timings are descriptive: other activity on the machine was not controlled, and
only the medians are quoted. `tests/content_gate.rs` reads
`bench/results/content.json`, so a publish that changes a fixture fails the
build until the Rust mirror is updated too.

## Tokens: what does a view cost?

`tokens.py` counts what the byte probes only estimate: the tokens a view costs
the model. It compresses every content fixture, a cargo run over twelve test
binaries, a 23 KB `find .` listing with `node_modules` and a 48 KB source file
as the hooks would (`scopelet compress --profile`), with the binary under test
(`single`) and, given `--baseline BINARY`, with a reference binary in its own
default format (`baseline`), each in its own cache. It then counts the raw
output and each view with `POST /v1/messages/count_tokens`, the free and exact
count of the model's tokenizer. Counts are net of the message frame (a message
holding `.`, less its one token: the API refuses an empty one). The summary,
per model, covers the cases every view counted: `single_vs_raw` and, with a
baseline, `single_vs_baseline` (tokens saved, percent, and the cases where the
view costs more). It refuses to run without `--live`, reads the key only from
`ANTHROPIC_API_KEY`, never overwrites its output, and a count that fails is
`null` in the report with its error, never zero.

```sh
cargo build --release --locked
ANTHROPIC_API_KEY=... python3 bench/tokens.py --live \
  --baseline /path/to/scopelet-0.11.1 --out bench/results/tokens-<date>.json
```

Flags: `--live` (required), `--scopelet BINARY` (default
`target/release/scopelet`), `--baseline BINARY`, `--model MODEL` (repeatable;
default `claude-opus-5-5` and `claude-haiku-5-5`), `--out PATH` (default
`bench/results/tokens-<UTC time>.json`, which must not exist).

The current report, `results/tokens-20261105-124.json`, counts the 1.2.4
release binary (`4a5d2280b2b0…`) on the 26 cases for `claude-opus-5-5` and
`claude-haiku-5-5`: 521,703 tokens raw, 38,471 in views, 92.6% fewer, and no
case costs more than its raw output (`rust_small`, under the file-read
threshold, passes through at 1,239). Every case counts exactly what 1.0 did:
the views of these outputs have not changed since, and
`tokens-20261105-122.json` counted the same for 1.2.2. `giant_unicode_line`'s
fact lies past the 1.1 KB prefix the view keeps of that one line: recoverable
with `expand`, not visible, as in the 1.0 report.

The kept `results/tokens.json` measured the 0.10.0 grammar parts, before the
format was unified: on its 26 cases compact-v5 cost 11.8% fewer view tokens
than v4 for both models, and no case cost more. Most of that gap was the
listing built for `artifacts` (4,169 tokens in v4, 1,630 in v5), a part 1.0
dropped. On the 24 cases measured for 0.10.0, v5 saved 6.1%: labels without
`input:` 3.4%, the short header 1.0%, CSV tables 1.8% (25% on a 1000-row JSON
array), `artifacts` nothing there and `outline` cost 0.1%. The three parts
that only rewrite v4's selection are the ones 1.0 keeps. Dropping the
explanation of cargo `totals` would save 14 of 926 tokens on the workspace
run, so it stays. `test_tokens.py` checks the counting, the summary and the
`--live` guard with a stand-in tokenizer.

## Live sessions: does a session cost fewer tokens?

`live.py` is the only benchmark that calls a model, and it refuses to run
without `--live`: each session is a real, billed `claude -p` run. It answers
the question the byte probes cannot: with the same task, does a session with
Scopelet read fewer tokens or make fewer calls, and does it still get the task
right?

Sixteen synthetic tasks live in `fixtures/live/tasks.json`, each built
deterministically by `live.py`:

| Task | What the session faces |
|---|---|
| `fix_test` | an off-by-one in a Python module whose 302-test suite prints a long report |
| `find_receipt` | one receipt id in a 20,000-line log |
| `count_failures` | failed events of one suite in a 5,000-line JSONL file |
| `review_diff` | the behavior change in a commit that also rewrites a large `package-lock.json` |
| `search_symbol` | the definition of a function called 1,800 times across 300 files (`rg`) |
| `git_log_find` | the commit, under a misleading subject, that flipped a sign (`git log -p`, 30 commits) |
| `listing_artifacts` | the project's own `.py` files in a tree full of `node_modules`, `.venv`, `build`, `target`, `__pycache__` |
| `large_file_fix` | a bug in one function of a 43 KB module, with tests that must pass |
| `stack_trace` | the deepest `Caused by` of a nested Java failure in a log with handled exceptions |
| `json_api` | open issues with one exact label in 200 minified GitHub-style objects |
| `build_warnings` | the one file with an error among 2,000 compiler warnings |
| `pytest_many` | two failing boundary cases among 600 tests (`unittest -v`; pytest is not assumed) |
| `build_warnings_medium` | the `path:line` of the one error among 300 warnings, each with its own `-->` (18 KB) |
| `test_report_medium` | one failing boundary case among 150 verbose tests, fixed until they pass (11 KB) |
| `grep_context` | the one `charge_card` call of 200 whose total, two lines above, holds a refund (`grep -rn -C2`, 23 KB) |
| `diff_medium` | the one behavior change in an uncommitted `git diff` of reworded docstrings and an equivalent rewrite (16 KB) |

The last four force views: their prompts impose the command as written,
without a pipe or redirection, and each output lies between 2 KB (above every
exact-size threshold) and 30 KB (below the size at which Claude Code saves an
output to a file and shows only a preview, which the hook leaves alone).
`build_warnings_medium` exits 0: Claude Code hands a failed command's result
to no hook that can replace it, so the first campaign's failing build showed
no view in any arm.

Each task is checked on the result, not on the wording: tests must pass with
the test file identical to a fresh build (run with a private bytecode cache),
an answer must contain the exact id, path, `path:line`, subject or count, and
none of the near misses a check lists as `forbidden` (the lookalike file, the
neighbouring line). A `path:line only` answer (`first_line`) is judged on its
first nonempty line, so an explanation that names a near miss to reject it
does not fail a right answer, as it did once in the first campaign. `test_live.py` checks that each task has one right answer,
which its check accepts and a near miss does not, and that the four
view-forcing tasks print between 2 and 30 KB.

Each arm runs every task in a fresh copy of its repository with its own
temporary `CLAUDE_CONFIG_DIR` and Scopelet config and cache, and no
inherited `SCOPELET_*` setting. `off` installs nothing; any other arm installs
its binary with `scopelet install --agent claude`, which then shows that
binary's own default format. Repetitions are paired: every round runs
every arm on every task, and the arm order rotates between rounds. `HOME` is
kept, because Claude Code's OAuth credentials live in the login keychain;
`--isolate-home` also replaces it when an API key is configured instead.
Sessions allow `Bash,Read,Edit,Write`, the tools a default session searches
with: naming `Grep` or `Glob` would make Claude Code leave Bash `grep` and
`find` to the user's shell aliases instead of its embedded ugrep and bfs.

```sh
cargo build --release --locked
cp target/release/scopelet /tmp/scopelet-new   # frozen for the campaign
python3 bench/live.py --live --runs 3 --model haiku --baseline off \
  --arm off --arm base=/path/to/scopelet-1.2.1 --arm new=/tmp/scopelet-new \
  --transcripts /tmp/transcripts --out bench/results/live-<date>-haiku.json
```

An arm is `off` or `NAME=BINARY`. Flags: `--live` (required), `--arm`
(repeatable; default `off` alone), `--task NAME` (repeatable; default all),
`--runs N` (paired rounds, default 3), `--model` (default `haiku`),
`--baseline NAME` (the arm the others are paired against, default `v4old`),
`--transcripts DIR`, `--timeout SECONDS` (default 900), `--isolate-home` and
`--out PATH` (default `bench/results/live-<UTC time>.json`, which must not
exist).

Each session records input, cache-creation, cache-read and output tokens,
turns, tool calls by name, cost and the models actually served (from
`modelUsage` and each message) from the stream-json result; a figure the
host did not report is `null`, never zero. `views_shown` counts the Scopelet
views and repeat references the model was actually shown: tool results in the
stream with a `[scopelet v5 `, `v4` or `compact-vN` header at a line start
(not the hook's raw response, not a quoted marker or a capture note), so a
campaign can tell whether it exercised the views at all. `--transcripts DIR` keeps each
session's raw stream-json, gzipped as `ROUND-TASK-ARM.jsonl.gz`, which
`nap.py` replays. A session that fails, times out or answers wrong stays in
the denominator. The report goes to `bench/results/live-<UTC time>.json` with
every record, per-task and overall medians and:

- `cost_per_success`: the billed cost of every run, failures included, over
  its successes (runs of unknown cost are left out of both and counted);
- `paired`, against `--baseline` (`v4old` by default): per (task, round) pair, the
  deltas of cost, total input and turns; their means; the delta of cost per
  success; each with a 95% interval from 10,000 bootstrap draws over tasks
  (a task's pairs stay together; fixed seed, standard library only).

Cost per success, not tokens, is the measure: in Claude Code the prompt
cache is most of the bill and tool outputs a few percent, so a turn more
costs more than a smaller view saves.

A release commit takes only `content.json` and `performance.json` from
`publish.py`, which replaces nothing else; live, token and NAP reports stay
until replaced on purpose. A report describes the
binaries it names, recorded by hash.
`test_live.py` checks the parsing, the checks, the fixtures and the `--live`
guard from recorded transcripts, without calling a model.

### 1.2.4 against no Scopelet, six rounds (November 2026)

`results/live-20261105-124-haiku.json` runs the sixteen tasks six times with
`off` and `new` (the 1.2.4 release binary, `4a5d2280b2b0…`), searching as a
default session does: Claude Code 2.1.318, every session served by
`claude-haiku-5-5`, every cost known. Six rounds, not three, so that one
unlucky session weighs half as much as in the campaign below.

| Arm | Correct | Cost | Cost per success | Delta vs off, 95% interval | Turns | Tool calls | Views shown |
|---|---:|---:|---:|---|---:|---:|---:|
| off | 96 | $0.2047 | $0.002132 | | 320 | 224 | 0 |
| new | 96 | $0.1858 | $0.001936 | −$0.000196 [−0.000378, −0.000043] | 332 | 236 | 34 |

Every session of both arms was right. A session with 1.2.4 cost 9.2% less on
average than one without Scopelet, and with no failure the cost per success
is the same figure, its whole interval below zero. Views reached the model on
the same six tasks as before (`fix_test`, `stack_trace` and the four
view-forcing tasks), and took 0.125 more turns per session [−0.021, +0.323]:
where a view leaves the answer out, the agent sometimes checks once more, and
that check costs less than reading the whole output. 1.2.1 to 1.2.4 changed
no view: the difference from the three-round campaign below is sampling, the
`git_log_find` miss there included.

### 1.2.1 against no Scopelet (November 2026)

`results/live-20261105-121-haiku.json` is the first campaign whose sessions
search the way a default Claude Code session does (`--allowedTools
Bash,Read,Edit,Write`; see the end of the next section for why that matters).
It runs the sixteen tasks three times with `off` and `new` (the 1.2.1 release
binary, `198a725e1f10…`): Claude Code 2.1.318, every session served by
`claude-haiku-5-5`, every cost known.

| Arm | Correct | Cost | Cost per success | Delta vs off, 95% interval | Turns | Tool calls | Views shown |
|---|---:|---:|---:|---|---:|---:|---:|
| off | 48 | $0.1024 | $0.002134 | | 160 | 112 | 0 |
| new | 47 | $0.0930 | $0.001978 | −$0.000156 [−0.000386, +0.000047] | 168 | 120 | 17 |

A session with 1.2.1 cost $0.001937 on average against $0.002134 without
Scopelet: a paired mean delta of −$0.000197 [−0.000413, −0.000015], about 9%
less, with the whole interval below zero. Cost per success, which also charges
the one failure, is 7% lower, its interval just reaching zero. Views reached
the model on six tasks (`fix_test`, `stack_trace` and the four view-forcing
tasks); `grep_context`, which every arm failed in the previous campaign, was
answered in all six sessions. The one failure is `git_log_find` in `new`, round
2: the model piped `git log -p` through `grep -B3 … | head -100`, which cut
the commit line from the hunk it needed, and named the wrong commit. That
output was 2.7 KB and reached the model unchanged; no view was involved.

### 1.2.0 against 1.1.3 (November 2026)

`results/live-20261104-120-haiku.json` runs the sixteen tasks three times with
`off`, `base` (1.1.3, `051fb0ab2901…`) and `new` (the 1.2.0 release binary,
`5fc6dbb2109c…`): Claude Code 2.1.318, every session served by
`claude-haiku-5-5`, every cost known. 1.2.0 adds failure-loop notes, which
need the same failure three times in a turn; no session of these tasks met
one, so the campaign checks for regressions and measures the compression
against no Scopelet.

| Arm | Correct | Cost | Cost per success | Delta vs base, 95% interval | Turns | Tool calls | Views shown |
|---|---:|---:|---:|---|---:|---:|---:|
| off | 47 | $0.1160 | $0.002469 | +$0.000193 [−0.000017, +0.000410] | 183 | 135 | 0 |
| base | 47 | $0.1070 | $0.002276 | | 189 | 141 | 21 |
| new | 47 | $0.1037 | $0.002206 | −$0.000070 [−0.000232, +0.000089] | 186 | 138 | 19 |

Each arm failed one session: `git_log_find` (base), `grep_context` (off and
new). The paired mean cost per session without Scopelet was higher than with
1.1.3, +$0.000189 [+0.000031, +0.000364], about 9%. 1.2.0 against 1.1.3 is
within noise either way, with as many successes: no regression, and no gain
these tasks can show. In this environment the tool results of every arm,
`off` included, had `charge_card` and `refund` replaced by `n` before the
model read them (the transcripts show `n(o, t)` where the files say
`charge_card(o, t)`), which is what made `grep_context` fail. The cause was
the harness, not Scopelet: `--allowedTools` named `Grep` and `Glob`, which
makes Claude Code 2.1.318 keep the user's shell aliases for `grep` and `find`
instead of its embedded ugrep and bfs, and the machine aliased `grep` to `rg`,
for which `grep -rn X` means "replace every match with `n`". Only Bash `grep`
calls were affected; the Grep tool and Read were not. Sessions now allow
`Bash,Read,Edit,Write`, as a default session searches; a probe session on the
same task then read `3:    charge_card(o, t)`.

### 1.0: one format against 0.11.1

The rule was set before the runs: ship the single format unless, in haiku,
the lower bound of its cost-per-success delta against `v4old` (the 0.11.1
release) is above zero, it has fewer successes than `v4old`, or its mean NAP
is more than 2 points under `v4old`'s.

`results/tokens-20261016-single.json` counts 26 cases with the API's token
counter: 521,703 tokens raw, 39,174 for 0.11.1's views and 38,471 for the
single format's, 1.8% fewer for both models. Smaller than v5's 6.1%: budgets
now reserve the short header's real size and measure labels as written, so
the bytes the grammar saves are spent on more evidence; `git_log_p`,
`listing`, `rust_large` and `tsc` show more and cost a little more.

`results/live-20261016-single-haiku.json` runs the sixteen tasks three times
with `off`, `v4old` and `single` (Claude Code 2.1.301, every session served by
`claude-haiku-5-5`, every cost known). It triggered the rule: `single`
answered 47 of 48. The one failure, on `grep_context`, answered
`src/m_g.py:55`, right, then explained why `src/m_d.py:30` was excluded, and
the check rejected any answer naming `m_d.py`. `build_warnings_medium` showed
no view in any arm: its build failed, and Claude Code hands a failed command's
result to no hook that can replace it. Both were the bench's, so the check now
judges a `path:line only` answer on its first line, the build exits 0, and the
campaign ran again in full. The first report stays as measured.

`results/live-20261016-single-haiku-rerun.json`, the same campaign after that
fix:

| Arm | Correct | Cost | Cost per success | Delta vs v4old, 95% interval | Turns | Tool calls | Views shown |
|---|---:|---:|---:|---|---:|---:|---:|
| off | 48 | $0.1072 | $0.002234 | +$0.000007 [−0.000239, +0.000256] | 165 | 117 | 0 |
| v4old | 48 | $0.1069 | $0.002227 | | 182 | 134 | 15 |
| single | 48 | $0.0961 | $0.002003 | **−$0.000224 [−0.000446, −0.000046]** | 166 | 118 | 16 |

The single format cost 10% less per successful task than 0.11.1, the interval
entirely below zero, with 0.33 fewer turns per session [−0.63, −0.06]. Views
reached the model on six tasks (`fix_test`, the four view-forcing tasks and
`build_warnings` or `stack_trace`); on the others the model narrowed its
commands itself or Claude Code saved the output to a file. On
`build_warnings_medium` the single view shows `src/ledger/settle.rs:88:17`
and the model answered in 2 turns every round; 0.11.1's view loses it among
the warnings' locations and took 3.

`results/nap-20261016-single-rerun.json` replays the rerun's `off` sessions
(18 steps, 3 draws each, `claude-haiku-5-5`, no failed call):

| Form | View bytes | Mean input tokens | NAP | Coarse NAP |
|---|---:|---:|---:|---:|
| raw | 294,984 | 11,086 | 0.91 | 0.96 |
| 0.11.1 | 78,354 | 4,541 | 0.43 | 0.57 |
| single | 77,657 | 4,602 | 0.54 | 0.67 |

The gain is `build_warnings_medium` (0.89 against 0.00): with the error's
location in view, the model answers instead of searching. `diff_medium` went
the other way (0.33 against 0.56), and `grep_context` and `stack_trace` kept
no next action in either view. `results/nap-20261016-single.json` replays the
first run's sessions: 0.51 for both views. No condition of the rule holds, so
1.0 ships the single format.

The reports below measured binaries from before 1.0, when the compact
version and v5's parts were still selectable; their arms name those versions.

`results/live-20261012-haiku.json` (Claude Code 2.1.296, Haiku, the first
four tasks, three paired rounds, 36 sessions) compared Scopelet off, 0.7.2's
compact-v3 and compact-v4: every task was done correctly but one, a
compact-v4 session that gave up on `count_failures` (11 of 12; the report first
counted it as a success, for a `41` in the path of a temporary directory), and no
session saving rose above run-to-run noise. One extra turn cost about 20,000
input tokens, the fixed context of a session about 37,000, and the paired
median ratio of v4 to off was 1.01 (from 0.50 to 1.53).

`results/live-20261016-v4-v5-haiku.json` pairs compact-v4 with compact-v5 (one
binary, haiku, 3 rounds of the four tasks). Both arms answered 12 of 12
correctly with a median of 3 tool calls, but v5's median total input was
higher (77,714 against 61,035 tokens): `count_failures` fell 17%, `review_diff`
held, `fix_test` and `find_receipt` rose. Paired sessions that took the same
tool path differ by under 0.3% (38,291 and 38,178; 61,124 and 61,037), so the
gap is the model choosing other paths, which v4 also did in its third round;
a 6% smaller view is below what twelve sessions can resolve. By the rule set
before the run (no higher median input or tool calls), v5 stays opt-in and v4
the default. The tasks run Python tests, so no `totals` line was involved.

### Cost per success: twelve tasks, four arms (October 2026)

`results/live-20261016-cps-haiku.json` runs the twelve tasks three times with
four arms of one frozen binary: `off`, `v4`, `v5g` (v5 with its grammar only,
`@5:labels,header,tables`) and `v5` (whole). Every session was served by
`claude-haiku-5-5`, every cost is known, and all 144 answered correctly.

| Arm | Cost | Cost per success | Delta vs v4, 95% interval | Turns | Tool calls |
|---|---:|---:|---|---:|---:|
| off | $0.0799 | $0.002220 | −$0.000114 [−0.000457, +0.000240] | 133 | 97 |
| v4 | $0.0840 | $0.002334 | | 163 | 127 |
| v5g | $0.0779 | $0.002164 | −$0.000170 [−0.000425, +0.000050] | 146 | 110 |
| v5 | $0.0823 | $0.002286 | −$0.000049 [−0.000335, +0.000261] | 160 | 124 |

`results/live-20261016-cps-sonnet.json` repeats v4 against v5g twice with
`claude-sonnet-5-5`: 48 of 48 correct, v5g +$0.00087 per success
[−0.00074, +0.00271], no difference either way.

The rule set before the runs made an arm the default only if, in haiku, the
upper bound of its cost-per-success delta against v4 was below zero, with as
many successes, a mean NAP at most 2 points under v4's, no more median turns,
and no significant loss in sonnet. No arm passes the first condition, so v4
stays the default and v5 stays opt-in with all its parts.

What the sessions show:

- A turn costs the same in every arm (median input per turn 19,324 tokens
  without Scopelet, 19,635 with v4): the session guidance is a few hundred
  tokens. Cost follows turns, and `off` took significantly fewer than v4
  (−0.83 per session [−1.39, −0.28]).
- The model saw few views: over 36 sessions per arm, 5 (v4) to 10 (v5g)
  results were Scopelet views (counted by hand then; `views_shown` now
  records it per session). It narrows most commands itself (`grep`,
  `head`, `| tail`), and 8 to 11 results per arm were over Claude Code's
  inline limit: Claude saves those to a file and shows a 2 KB preview, which
  the hook leaves alone in every arm (see `docs/design.md`). A failing test at
  the end of a long run is not in that preview (`pytest_many`).
- After a v5 listing folded by `artifacts`, the model wrote that the output
  "looks truncated and decorated" and counted again (`listing_artifacts`: 14
  tool calls in v5 against 4 without Scopelet).
- In `build_warnings`, a view under the 4 KB test budget keeps the
  `error[E0308]` line but not the `--> src/ledger/settle.rs:88:17` below it:
  that location ranks with the first occurrence of every distinct warning and
  loses to them. v4 took 13 tool calls there, `off` 6. In 1.0 a location
  right below the first diagnostic of its template ranks with it
  (`build_warnings_medium` forces that view).
- In this environment `find` resolves to `fd` (sessions keep the user's
  shell), so every arm met `fd` errors and retried: noise shared by all arms.


## Next action: does a view change what the agent does next?

`nap.py` measures next-action preservation, after CoACT, without a trained
model. It replays the `off` transcripts `live.py --transcripts` kept: at each
Bash or Grep result, the conversation up to that result is rebuilt (the task
prompt, assistant turns without their thinking blocks, earlier results as
recorded) and the result is shown in up to three forms, each view produced by
the real hook (`scopelet hook claude` on a simulated `PostToolUse`, after the
task prompt as `UserPromptSubmit`): `raw`, the view of the reference binary
given with `--baseline` (`baseline`, such as the 0.11.1 release) and the view
of the binary under test (`single`, `--scopelet`). Steps where no condition
changed the output (below the profile's
exact-size threshold) are skipped. Each form goes to `POST /v1/messages` with
a short agent prompt and Bash, Read, Edit, Grep, Glob and Write tools, the
shared prefix cached; sampling cannot be set on current models, so each form
is drawn three times.

The next action is decomposed into its tool, program, paths, search pattern
and line range, or a final answer judged by the task's own check. A form's
NAP at a step is the share of its draws equal to raw's most frequent action;
raw's own share is the noise floor. Input tokens are the API's exact usage. A
failed call is `null` with its error, never zero. It refuses to run without
`--live`, reads the key only from `ANTHROPIC_API_KEY` and never writes into
an existing output directory. `test_nap.py` checks the rebuilding, the
decomposition, the scoring and the guards with a stand-in client.

```sh
python3 bench/live.py --live --arm off ... --transcripts /tmp/tx
ANTHROPIC_API_KEY=... python3 bench/nap.py --live --transcripts /tmp/tx \
  --scopelet /tmp/scopelet-single --baseline /path/to/scopelet-0.11.1 --out /tmp/nap
```

Flags: `--live` (required), `--transcripts DIR` (required), `--scopelet
BINARY` (default `target/release/scopelet`), `--baseline BINARY`, `--arm NAME`
(whose transcripts to replay, default `off`), `--model` (default
`claude-haiku-5-5`), `--draws N` (default 3), `--workers N` (default 4) and
`--out DIR` (required, must not exist). The report names each condition's
binary by hash.

`results/nap-20261105-124.json` is the current replay: the 96 `off` sessions
of the six-round campaign (`live-20261105-124-haiku.json`), with raw output
and the 1.2.4 release binary's view (`single`, `4a5d2280b2b0…`),
`claude-haiku-5-5`, 3 draws each. Of their large results, 23 were saved by
Claude Code (persisted; every arm shows the same preview); 35 steps remain, no
failed call:

| Form | View bytes | Mean input tokens | NAP | Coarse NAP |
|---|---:|---:|---:|---:|
| raw | 583,265 | 11,250 | 0.95 | 1.00 |
| single | 152,652 | 4,632 | 0.57 | 0.67 |

It confirms the replay below on twice the steps. The view kept the next
action on every step of `build_warnings_medium` and `test_report_medium`, and
on 16 of 18 draws of `fix_test` (the other two looked at the same files
through Bash, with `cat` and `ls`). On `build_warnings` and `stack_trace` the agent made the same kind of
call on the same file with a different search pattern (`Caused` rather than
`error`), which the strict NAP counts as a different action. On `grep_context`
(6 steps) and `diff_medium` (6, kept on 8 of 18 draws) it made one verifying
call before answering, as below. In the live sessions these changes cost 0.125
turns per session and still left every session right and 9.2% cheaper.

`results/nap-20261105-122.json` replayed the three-round campaign: the 48 `off` sessions
of the 1.2.1 campaign (`live-20261105-121-haiku.json`), with raw output and
the 1.2.2 release binary's view (`single`, `59d26d8cee4a…`), `claude-haiku-5-5`,
3 draws each. Of their large results, 13 were saved by Claude Code (persisted;
every arm shows the same preview); 17 steps remain, no failed call:

| Form | View bytes | Mean input tokens | NAP | Coarse NAP |
|---|---:|---:|---:|---:|
| raw | 281,361 | 11,202 | 0.92 | 1.00 |
| single | 73,774 | 4,637 | 0.59 | 0.63 |

The view kept the next action on every step of `fix_test`,
`build_warnings_medium` and `test_report_medium` (9 steps), where the failure
or the error's location is in the view. On `grep_context` (3 steps) the raw
output let the model answer at once; with the view, which says
`gaps are not absence`, it ran one more search for `refund` first. The prompt
names that word, but prompt anchors are specific terms only (identifiers,
paths, quoted text, error codes), so the two `refund` lines among 200 calls
were not ranked in. On `diff_medium` (3 steps) it read `quota.py` or diffed it
again before answering on six of nine draws. The other two steps
(`build_warnings`, `stack_trace`) are noise: raw's own NAP there is 0.33. A view
costs a verifying call where it leaves the answer out, and the live campaign
shows that call is cheaper than reading everything.

`results/nap-20261016.json` (before 1.0: four forms, raw, compact-v4, v5 with
its grammar only and v5 whole) replays the 36 `off` sessions of the haiku
campaign with `claude-haiku-5-5`. Of their large results, 8 were saved by
Claude Code (persisted; every arm shows the same preview) and one Grep was cut
by the host; 8 steps remain, 3 draws each, no failed call:

| Form | View bytes | Mean input tokens | NAP | Coarse NAP |
|---|---:|---:|---:|---:|
| raw | 161,595 | 11,799 | 0.92 | 1.00 |
| v4 | 43,538 | 4,098 | 0.38 | 0.46 |
| v5 grammar only | 39,578 | 3,927 | 0.38 | 0.46 |
| v5 | 20,372 | 2,487 | 0.38 | 0.42 |

Every form kept the next action of `fix_test` (3 steps: the failure is in
every view). On `listing_artifacts` (3 steps) and `git_log_find` (1), the raw
output let the model answer at once; with any view it ran one more command
first. v5 changes the next action no more often than v4 (condition (c) holds),
but every compressed view changes it on 5 of 8 steps, consistent with the extra
turns of the live sessions. Eight steps are few: this measures a
direction, not a rate.
