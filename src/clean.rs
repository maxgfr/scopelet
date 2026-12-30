//! Display-only cleaning of text lines for compact views.
//!
//! Stored bytes, line counts and absolute line labels never change: every
//! function here maps one source line to one displayed line, so `input:N`
//! keeps pointing at the same original line and `expand --find` keeps
//! searching the original bytes.
use std::borrow::Cow;

/// The line without its `\n` or `\r\n` terminator.
pub(crate) fn body(line: &str) -> &str {
    let line = line.strip_suffix('\n').unwrap_or(line);
    line.strip_suffix('\r').unwrap_or(line)
}

/// `text.lines().count()` in one vectorized pass: one line per `\n`, plus an
/// unterminated final line.
pub(crate) fn line_count(text: &str) -> usize {
    memchr::memchr_iter(b'\n', text.as_bytes()).count()
        + usize::from(!text.is_empty() && !text.ends_with('\n'))
}

/// What a terminal would have left on screen for this line: terminal control
/// sequences removed and only the last carriage-return overwrite kept.
pub(crate) fn line_view(line: &str) -> Cow<'_, str> {
    line_view_keeping(line, |_| None).0
}

/// Written between the texts of one line that a carriage return separated.
pub(crate) const REWRITTEN: char = '\u{240d}';

/// Bytes of overwritten text shown in front of a line's last state.
const REWRITTEN_ROOM: usize = 512;

/// `line_view` that also shows the overwritten texts `keep` ranks, one per
/// template, each followed by `REWRITTEN`: an error printed before a progress
/// bar redrew its line is not on the screen any more, but it was reported.
/// They take `REWRITTEN_ROOM` at most, the lowest rank first, so the last
/// state is always in view.
/// The second value says whether overwritten text was left out.
pub(crate) fn line_view_keeping(
    line: &str,
    keep: impl Fn(&str) -> Option<u8>,
) -> (Cow<'_, str>, bool) {
    let body = body(line);
    if memchr::memchr2(0x1b, b'\r', body.as_bytes()).is_none() {
        return (Cow::Borrowed(body), false);
    }
    let stripped = without_escapes(body);
    // A progress bar rewrites the line with `\r`; the last non-empty segment is
    // the final state. Skipping empties keeps a trailing `\r` from blanking it.
    let mut segments = stripped.split('\r').filter(|segment| !segment.is_empty());
    let last = segments.next_back().unwrap_or("");
    let mut hidden = false;
    let mut key = String::new();
    let mut templates: foldhash::HashSet<String> = Default::default();
    // Rank, position and text of each overwritten text worth showing.
    let mut kept: Vec<(u8, usize, &str)> = Vec::new();
    for (i, segment) in segments.filter(|segment| *segment != last).enumerate() {
        if let Some(rank) = keep(segment) {
            if templates.is_empty() {
                template_into(last, &mut key);
                templates.insert(key.clone());
            }
            template_into(segment, &mut key);
            if !templates.contains(&key) {
                templates.insert(key.clone());
                kept.push((rank, i, segment));
                continue;
            }
        }
        hidden = true;
    }
    kept.sort_unstable();
    let mut room = REWRITTEN_ROOM;
    let mut shown: Vec<(usize, &str)> = Vec::new();
    for (_, i, segment) in kept {
        if segment.len() + REWRITTEN.len_utf8() <= room {
            room -= segment.len() + REWRITTEN.len_utf8();
            shown.push((i, segment));
            continue;
        }
        hidden = true;
        if shown.is_empty() {
            let cut = (0..=room).rev().find(|&at| segment.is_char_boundary(at));
            shown.push((i, &segment[..cut.unwrap_or(0)]));
            room = 0;
        }
    }
    shown.sort_unstable();
    let mut view = String::new();
    for (_, segment) in shown {
        view.push_str(segment);
        view.push(REWRITTEN);
    }
    view.push_str(last);
    (Cow::Owned(view), hidden)
}

/// Remove ANSI CSI, OSC and two-byte escape sequences. Only ASCII bytes are
/// dropped, so the remainder is still the original UTF-8.
pub(crate) fn without_escapes(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != 0x1b {
            out.push(bytes[i]);
            i += 1;
            continue;
        }
        i += 1;
        match bytes.get(i) {
            Some(b'[') => {
                i += 1;
                while i < bytes.len() && (0x30..=0x3f).contains(&bytes[i]) {
                    i += 1;
                }
                while i < bytes.len() && (0x20..=0x2f).contains(&bytes[i]) {
                    i += 1;
                }
                if i < bytes.len() && (0x40..=0x7e).contains(&bytes[i]) {
                    i += 1;
                }
            }
            Some(b']') => {
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == 0x07 {
                        i += 1;
                        break;
                    }
                    // Its own end, or the next sequence: one left open hides
                    // nothing that comes after another began.
                    if bytes[i] == 0x1b {
                        i += 2 * usize::from(bytes.get(i + 1) == Some(&b'\\'));
                        break;
                    }
                    i += 1;
                }
            }
            Some(b) if (0x20..=0x2f).contains(b) => {
                while i < bytes.len() && (0x20..=0x2f).contains(&bytes[i]) {
                    i += 1;
                }
                if i < bytes.len() && (0x30..=0x7e).contains(&bytes[i]) {
                    i += 1;
                }
            }
            // Private two-byte sequences programs do print: save and restore the
            // cursor, the keypad modes; and `c`, a full reset.
            Some(b'7' | b'8' | b'=' | b'>' | b'c') => i += 1,
            Some(b) if (0x40..=0x5f).contains(b) => i += 1,
            _ => {}
        }
    }
    String::from_utf8(out).expect("removing ASCII bytes preserves UTF-8")
}

/// Key under which lines that differ only by counters, identifiers or
/// alignment coincide. These become `#`: digit runs, decimal numbers and
/// measurements (`12.4s`, `42ms`, `1.2KiB`, `37%`), UUIDs, `0x` addresses and
/// hex runs of at least seven characters containing a digit (short Git
/// hashes). Whitespace runs become one space.
#[cfg(test)]
pub(crate) fn template(line: &str) -> String {
    let mut out = String::new();
    template_into(line, &mut out);
    out
}

/// `template` into a caller-owned buffer, so a scan over many lines allocates
/// once instead of once per line.
pub(crate) fn template_into(line: &str, out: &mut String) {
    template_with(line, out, |_, _| {});
}

/// The masked parts of a line, in order: the byte range of a whole number,
/// None for any other (a measurement, a hash, a counter inside a name).
/// Lines of one template have as many parts, each in the same place.
pub(crate) fn numbers_into(line: &str, key: &mut String, out: &mut Vec<Option<(u32, u32)>>) {
    out.clear();
    template_with(line, key, |start, end| {
        let number = line.as_bytes()[start..end].iter().all(u8::is_ascii_digit);
        let whole = start == 0 || !line.as_bytes()[start - 1].is_ascii_alphanumeric();
        out.push((number && whole).then_some((start as u32, end as u32)));
    });
}

/// The byte ranges of a line's timestamps.
pub(crate) fn timestamps(line: &str) -> Vec<std::ops::Range<usize>> {
    TIMESTAMP.find_iter(line).map(|m| m.range()).collect()
}

fn template_with(line: &str, out: &mut String, mut masked: impl FnMut(usize, usize)) {
    out.clear();
    out.reserve(line.len());
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if let Some(width) = whitespace_at(line, i) {
            i += width;
            while let Some(width) = whitespace_at(line, i) {
                i += width;
            }
            out.push(' ');
        } else if bytes[i].is_ascii_alphanumeric() {
            let start = i;
            if let Some(end) = uuid_at(bytes, start).or_else(|| measurement_at(line, start)) {
                out.push('#');
                masked(start, end);
                i = end;
                continue;
            }
            while i < bytes.len() && bytes[i].is_ascii_alphanumeric() {
                i += 1;
            }
            let word = &line[start..i];
            let digits = word.bytes().filter(u8::is_ascii_digit).count();
            let address = word.len() > 2
                && (word.starts_with("0x") || word.starts_with("0X"))
                && word[2..].bytes().all(|b| b.is_ascii_hexdigit());
            if digits == word.len()
                || address
                || (word.len() >= 7 && digits > 0 && word.bytes().all(|b| b.is_ascii_hexdigit()))
            {
                out.push('#');
                masked(start, i);
            } else {
                // A trailing counter inside a name (`module12`, `shard3`) is
                // an index, not part of the name: `module12.test.js` and
                // `module13.test.js` are the same line to a reader.
                let stem = word.trim_end_matches(|c: char| c.is_ascii_digit());
                out.push_str(stem);
                if stem.len() < word.len() {
                    out.push('#');
                    masked(start + stem.len(), i);
                }
            }
        } else if bytes[i] == b'#' {
            out.push(HASH_SIGN);
            i += 1;
        } else if bytes[i].is_ascii() {
            out.push(bytes[i] as char);
            i += 1;
        } else {
            let c = line[i..].chars().next().unwrap();
            out.push(c);
            i += c.len_utf8();
        }
    }
}

/// Stands in a template for a `#` of the line, so that `#` is always a masked
/// part and two lines of one template have the same ones.
const HASH_SIGN: char = '\u{1}';

/// Units a measurement may carry right after its number. `Z` is the UTC
/// designator closing a timestamp's fraction (`12:00:01.137Z`).
const UNITS: &[&str] = &[
    "Z", "ns", "us", "ms", "s", "m", "min", "h", "d", "b", "B", "k", "K", "kb", "kB", "KB", "Ki",
    "KiB", "M", "mb", "MB", "Mi", "MiB", "G", "gb", "GB", "Gi", "GiB", "T", "TB", "Ti", "TiB",
    "px", "x",
];

fn word_ends(bytes: &[u8], i: usize) -> bool {
    bytes.get(i).is_none_or(|b| !b.is_ascii_alphanumeric())
}

/// End of a number at `start` (decimals included) followed by nothing, a
/// known unit or `%`, when the word stops there: `12`, `12.4s`, `1.2KiB`.
fn measurement_at(line: &str, start: usize) -> Option<usize> {
    let bytes = line.as_bytes();
    let digits = |mut i: usize| {
        while bytes.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
        i
    };
    let mut i = digits(start);
    if i == start {
        return None;
    }
    if bytes.get(i) == Some(&b'.') && bytes.get(i + 1).is_some_and(u8::is_ascii_digit) {
        i = digits(i + 1);
    }
    if bytes.get(i) == Some(&b'%') {
        return Some(i + 1);
    }
    let mut end = i;
    while bytes.get(end).is_some_and(u8::is_ascii_alphabetic) {
        end += 1;
    }
    (word_ends(bytes, end) && (end == i || UNITS.contains(&&line[i..end]))).then_some(end)
}

/// End of a UUID (8-4-4-4-12 hex digits) at `start`.
fn uuid_at(bytes: &[u8], start: usize) -> Option<usize> {
    let mut i = start;
    for (n, width) in [8, 4, 4, 4, 12].into_iter().enumerate() {
        if n > 0 {
            (bytes.get(i) == Some(&b'-')).then_some(())?;
            i += 1;
        }
        let run = bytes.get(i..i + width)?;
        run.iter().all(u8::is_ascii_hexdigit).then_some(())?;
        i += width;
    }
    word_ends(bytes, i).then_some(i)
}

/// ASCII digits: Unicode `\d` costs compiling a larger engine on every call.
static TIMESTAMP: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
    regex::Regex::new(
        r"(?-u:\b)[0-9]{4}-[0-9]{2}-[0-9]{2}(?:[T ][0-9]{2}:[0-9]{2}(?::[0-9]{2}(?:[.,][0-9]+)?)?(?:Z|[+-][0-9]{2}:?[0-9]{2})?)?|(?-u:\b)[0-9]{2}:[0-9]{2}:[0-9]{2}(?:[.,][0-9]+)?",
    )
    .unwrap()
});

/// Key under which repetitions of one diagnostic coincide: only timestamps
/// become `#`. Counters, identifiers and addresses in an error are evidence,
/// so they stay part of the key and distinct errors stay distinct.
pub(crate) fn diagnostic_key_into(line: &str, out: &mut String) {
    out.clear();
    let mut last = 0;
    for m in TIMESTAMP.find_iter(line) {
        out.push_str(&line[last..m.start()]);
        out.push('#');
        last = m.end();
    }
    out.push_str(&line[last..]);
}

/// Width in bytes of the whitespace character starting at `i`, if any. ASCII
/// is decided from the byte; anything else is decoded so Unicode whitespace
/// (no-break space, ideographic space, ...) collapses exactly as before.
fn whitespace_at(line: &str, i: usize) -> Option<usize> {
    let byte = *line.as_bytes().get(i)?;
    if byte.is_ascii() {
        // The ASCII members of `char::is_whitespace`: tab through carriage
        // return (vertical tab and form feed included) and space.
        return matches!(byte, 0x09..=0x0D | b' ').then_some(1);
    }
    let c = line[i..].chars().next()?;
    c.is_whitespace().then_some(c.len_utf8())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The character-by-character template this byte scan replaced, before
    /// measurements, UUIDs and addresses were masked: the cases below keep
    /// checking the scan's whitespace and Unicode handling.
    fn reference_template(line: &str) -> String {
        let mut out = String::new();
        let mut chars = line.char_indices().peekable();
        while let Some((start, c)) = chars.next() {
            if c.is_whitespace() {
                while chars.peek().is_some_and(|(_, c)| c.is_whitespace()) {
                    chars.next();
                }
                out.push(' ');
            } else if c.is_ascii_alphanumeric() {
                let mut end = start + 1;
                while let Some(&(i, c)) = chars.peek() {
                    if !c.is_ascii_alphanumeric() {
                        break;
                    }
                    end = i + 1;
                    chars.next();
                }
                let word = &line[start..end];
                let digits = word.bytes().filter(u8::is_ascii_digit).count();
                if digits == word.len()
                    || (word.len() >= 8
                        && digits > 0
                        && word.bytes().all(|b| b.is_ascii_hexdigit()))
                {
                    out.push('#');
                } else {
                    let stem = word.trim_end_matches(|c: char| c.is_ascii_digit());
                    out.push_str(stem);
                    if stem.len() < word.len() {
                        out.push('#');
                    }
                }
            } else {
                out.push(c);
            }
        }
        out
    }

    #[test]
    fn byte_template_matches_the_character_template() {
        let cases = [
            "",
            "plain words here",
            "  leading\t\x0B\x0Cmixed \r spaces  ",
            "\x1c\x1d\x1e\x1f control bytes stay",
            "module12.test.js took 42 ms",
            "deadbeef 12345678 abc12345 a1 é1 1é",
            "no-break\u{a0}space and\u{3000}ideographic\u{2028}separator",
            "\u{85}next line\u{85}\u{85}twice",
            "émoji 🎉 then 日本語 words 3 times",
            "tab\tvt\x0Bff\x0Ccr\rnl\nend",
            "unicode digits ٣٤ are not ascii 34",
            "trailing counters shard3 build007 v2",
        ];
        for line in cases {
            let mut out = String::new();
            template_into(line, &mut out);
            assert_eq!(out, reference_template(line), "{line:?}");
        }
    }

    #[test]
    fn line_count_matches_str_lines() {
        for text in ["", "a", "a\n", "\n", "a\nb", "a\n\n", "a\r\nb\r\n", "\n\nx"] {
            assert_eq!(line_count(text), text.lines().count(), "{text:?}");
        }
    }

    #[test]
    fn views_drop_terminators_escapes_and_overwritten_segments() {
        assert_eq!(line_view("plain\r\n"), "plain");
        assert_eq!(line_view("\x1b[31mFAILED\x1b[0m tests\n"), "FAILED tests");
        assert_eq!(line_view("10%\r50%\r100% done\n"), "100% done");
        assert_eq!(line_view("done\r\r\n"), "done");
        assert_eq!(line_view("\x1b]0;title\x07é\x1b[K\n"), "é");
        assert_eq!(line_view("\x1b(Bx"), "x");
        assert_eq!(line_view("\x1bMx"), "x");
    }

    #[test]
    fn overwritten_text_worth_keeping_is_shown_and_the_rest_is_reported() {
        let view = |line| {
            let keep = |s: &str| s.contains("error").then_some(0);
            let (view, hidden) = line_view_keeping(line, keep);
            (view.into_owned(), hidden)
        };
        assert_eq!(view("plain\r\n"), ("plain".into(), false));
        assert_eq!(view("\x1b[31mred\x1b[0m\r\r\n"), ("red".into(), false));
        assert_eq!(view("same\rsame\n"), ("same".into(), false));
        assert_eq!(view("10%\r100%\n"), ("100%".into(), true));
        assert_eq!(
            view("error: disk full\r100%\n"),
            ("error: disk full\u{240d}100%".into(), false)
        );
        assert_eq!(
            view("1%\rerror: a\r2%\rerror: b\r3%\n"),
            ("error: a\u{240d}error: b\u{240d}3%".into(), true)
        );
        // A counter that names errors is progress, not a new error each time.
        assert_eq!(
            view("1% 0 errors\r2% 0 errors\r3% 0 errors\n"),
            ("3% 0 errors".into(), true)
        );
    }

    #[test]
    fn templates_mask_measurements_uuids_addresses_and_short_hashes() {
        assert_eq!(
            template("ok in 12.4s, 42ms, 1.2KiB, 512Mi, [ 37%]"),
            "ok in #, #, #, #, [ #]"
        );
        assert_eq!(
            template("pod 0f9e8d7c-0017-4b3a-9c8d-7e6f5a4b3c2d ready"),
            "pod # ready"
        );
        assert_eq!(template("pc=0x5f3a2d addr=0x18 +0x1d"), "pc=# addr=# +#");
        assert_eq!(template("2026-09-30T12:00:03.411Z GET"), "#-#-30T#:#:# GET");
        assert_eq!(template("index 1a2b3c4..5d6e7f8 100644"), "index #..# #");
        // A word that only starts with a number is not a measurement.
        assert_eq!(template("2nd attempt 64bits 3a"), "2nd attempt 64bits 3a");
        assert_eq!(
            template("module12.test.js took 42 ms (0x00ff00aa1234)"),
            "module#.test.js took # ms (#)"
        );
    }

    #[test]
    fn diagnostic_keys_mask_timestamps_only() {
        let key = |line| {
            let mut out = String::new();
            diagnostic_key_into(line, &mut out);
            out
        };
        assert_eq!(
            key("2026-09-30T12:00:01.123Z ERROR conn refused 10.0.3.7:5432 (attempt 3/5)"),
            "# ERROR conn refused 10.0.3.7:5432 (attempt 3/5)"
        );
        assert_eq!(
            key("2026-09-30 12:01:02.811 ERROR 4182 --- [main] failed"),
            "# ERROR 4182 --- [main] failed"
        );
        assert_eq!(
            key("[12:00:01] error: case 7 failed"),
            "[#] error: case 7 failed"
        );
        assert_eq!(key("2026-09-30T12:00:01+02:00 fatal: x"), "# fatal: x");
        assert_eq!(key("error: case 7 failed"), "error: case 7 failed");
    }

    #[test]
    fn templates_mask_counters_ids_and_alignment_only() {
        assert_eq!(
            template("progress 0042: unchanged  x"),
            "progress #: unchanged x"
        );
        assert_eq!(template("id=deadbeef01 name=added"), "id=# name=added");
        assert_eq!(template("error: case 7 failed"), "error: case # failed");
        assert_eq!(template("café 3"), "café #");
        // A `#` of the line is not a masked part.
        assert_ne!(template("job # done"), template("job 4 done"));
    }
}
