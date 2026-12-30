//! Compiled once per operation, shared by streaming scans and saved-source recovery.
use crate::model::Record;
use anyhow::{Result, ensure};
use regex::{Regex, RegexBuilder, RegexSet, RegexSetBuilder};

pub(crate) struct Search {
    patterns: Vec<Regex>,
    set: Option<RegexSet>,
    all: bool,
    context: usize,
    /// A pattern can match nothing at all (`^$`, `x*`).
    empty: bool,
    /// Lines match without their terminal control sequences too.
    shown: bool,
    /// A pattern holds `␍`, which a view writes for a carriage return.
    rewritten: bool,
}
impl Search {
    pub(crate) fn new(
        patterns: &[String],
        all: bool,
        regex: bool,
        ignore_case: bool,
        context: usize,
    ) -> Result<Self> {
        ensure!(
            !patterns.is_empty() && patterns.len() <= 64,
            "provide 1..64 search patterns"
        );
        ensure!(context <= 1000, "context must be <= 1000 lines");
        let strings: Vec<_> = patterns
            .iter()
            .map(|p| if regex { p.clone() } else { regex::escape(p) })
            .collect();
        let patterns = strings
            .iter()
            .map(|p| {
                RegexBuilder::new(p)
                    .multi_line(true)
                    .crlf(true)
                    .case_insensitive(ignore_case)
                    .build()
            })
            .collect::<Result<Vec<_>, _>>()?;
        let set = if strings.len() > 1 {
            RegexSetBuilder::new(&strings)
                .multi_line(true)
                .crlf(true)
                .case_insensitive(ignore_case)
                .build()
                .ok()
        } else {
            None
        };
        Ok(Self {
            rewritten: strings.iter().any(|p| p.contains(crate::clean::REWRITTEN)),
            empty: patterns.iter().any(|p| p.is_match("")),
            patterns,
            set,
            all,
            context,
            shown: false,
        })
    }
    /// Also find text as a view shows it: colours split `FAILED test_x` in an
    /// original, and a reader copies what it was shown. So does `␍`, which stands
    /// for the text a carriage return overwrote.
    pub(crate) fn matching_shown_text(mut self) -> Self {
        self.shown = true;
        self
    }
    fn any(&self, text: &str) -> bool {
        self.set.as_ref().map_or_else(
            || self.patterns.iter().any(|p| p.is_match(text)),
            |set| set.is_match(text),
        )
    }
    /// Whether a pattern matches this line.
    fn line(&self, line: &str) -> bool {
        self.any(line) && (!self.empty || self.patterns.iter().any(|p| found(p, line)))
    }
    /// Whether a record with this searchable content is kept: for a text,
    /// exactly when `apply` finds something in it.
    pub(crate) fn matches(&self, content: &str) -> bool {
        if self.all {
            self.set.as_ref().map_or_else(
                || self.patterns.iter().all(|p| p.is_match(content)),
                |set| set.matches(content).len() == self.patterns.len(),
            ) && (!self.empty || self.patterns.iter().all(|p| found(p, content)))
        } else {
            self.line(content)
        }
    }

    pub(crate) fn apply(&self, records: Vec<Record>) -> Vec<Record> {
        let mut out = Vec::new();
        for mut r in records {
            let content = r.searchable_ref();
            let shown = self.shown && memchr::memchr(0x1b, content.as_bytes()).is_some();
            let rewritten =
                self.shown && self.rewritten && memchr::memchr(b'\r', content.as_bytes()).is_some();
            if !shown && !rewritten && !self.matches(&content) {
                if self.shown && r.value.is_none() {
                    out.extend(self.shown_json(&r));
                }
                continue;
            }
            if r.value.is_some()
                || self
                    .patterns
                    .iter()
                    .any(|p| p.find_iter(&content).any(|m| across_lines(m.as_str())))
            {
                out.push(r);
                continue;
            }
            let text = std::mem::take(&mut r.text);
            let lines: Vec<_> = text.split_inclusive('\n').collect();
            let mut spans: Vec<(usize, usize)> = Vec::new();
            let mut matched = vec![false; lines.len()];
            self.mark(&text, &mut matched);
            if shown {
                let view = rewrite(&lines, |line| crate::clean::without_escapes(line).into());
                self.mark(&view, &mut matched);
            }
            if rewritten {
                let view = rewrite(&lines, |line| crate::compress::shown_line(line).0);
                self.mark(&view, &mut matched);
            }
            for i in (0..lines.len()).filter(|&i| matched[i]) {
                let start = i.saturating_sub(self.context);
                let end = (i + self.context + 1).min(lines.len());
                if let Some(last) = spans.last_mut().filter(|last| start <= last.1) {
                    last.1 = last.1.max(end);
                } else {
                    spans.push((start, end));
                }
            }
            if spans.is_empty() {
                // Blank lines matched together (`\n\n`) are in the text.
                if self.patterns.iter().any(|p| found(p, &text)) {
                    r.text = text;
                    out.push(r);
                }
                continue;
            }
            out.extend(windows(&r, &lines, spans));
        }
        out
    }
    /// Mark the lines of `text` that hold a match, or part of one. Matches are
    /// found in the whole text, where `\A` is its beginning only and blank lines
    /// can be matched together.
    fn mark(&self, text: &str, matched: &mut [bool]) {
        let ends: Vec<usize> = memchr::memchr_iter(b'\n', text.as_bytes())
            .map(|end| end + 1)
            .chain((!text.ends_with('\n')).then_some(text.len()))
            .collect();
        for pattern in &self.patterns {
            // Matches in one line each say no more than the first of a line.
            let alone = !pattern.find_iter(text).any(|m| m.as_str().contains('\n'));
            // The line looked at and where the search resumes.
            let (mut line, mut at) = (0, 0);
            while let Some(m) = (at <= text.len())
                .then(|| pattern.find_at(text, at))
                .flatten()
            {
                while line < ends.len() && ends[line] <= m.start() {
                    line += 1;
                }
                if line == ends.len() {
                    break;
                }
                let next = m.start() + text[m.start()..].chars().next().map_or(1, char::len_utf8);
                if m.is_empty() && !has_room(text, m.start()) {
                    // Between `\r` and `\n`: the next line may still match.
                    at = next;
                    continue;
                }
                matched[line] = true;
                while ends[line] < m.end() {
                    line += 1;
                    matched[line] = true;
                }
                // Blank lines matched together may overlap: the last of them is
                // searched again, those before it are not.
                let start = if line == 0 { 0 } else { ends[line - 1] };
                at = if alone {
                    ends[line]
                } else if start > m.start() {
                    start
                } else if m.is_empty() {
                    next
                } else {
                    m.end()
                };
                if at == text.len() {
                    break;
                }
            }
        }
    }
    /// The lines of a JSON original that hold a match in what a view shows of
    /// it. Only for a text without any match of its own: what a pattern finds
    /// in the source's bytes never depends on how the source is shown.
    fn shown_json(&self, record: &Record) -> Vec<Record> {
        let lines: Vec<_> = record.text.split_inclusive('\n').collect();
        let starts: Vec<usize> = lines
            .iter()
            .scan(0, |end, line| {
                let start = *end;
                *end += line.len();
                Some(start)
            })
            .collect();
        let line = |offset: usize| starts.partition_point(|&s| s <= offset).saturating_sub(1);
        let mut found: Vec<(usize, usize)> = Vec::new();
        crate::shown_json::Shown::parts(&record.text, |start, json| {
            let matches = self.patterns.iter().flat_map(|p| p.find_iter(&json.text));
            found.extend(matches.filter(|m| !m.is_empty()).map(|m| {
                let (first, last) = json.source(m.range());
                let end = line(start + last) + self.context + 1;
                (
                    line(start + first).saturating_sub(self.context),
                    end.min(lines.len()),
                )
            }));
        });
        found.sort_unstable();
        let mut spans: Vec<(usize, usize)> = Vec::new();
        for (start, end) in found {
            match spans.last_mut().filter(|last| start <= last.1) {
                Some(last) => last.1 = last.1.max(end),
                None => spans.push((start, end)),
            }
        }
        windows(record, &lines, spans)
    }
}

/// The text of `lines`, each as `view` writes it: they stay as many.
fn rewrite<'a>(lines: &[&'a str], view: impl Fn(&'a str) -> std::borrow::Cow<'a, str>) -> String {
    let mut text = String::with_capacity(lines.iter().map(|line| line.len()).sum());
    for line in lines {
        let body = line.strip_suffix('\n');
        text.push_str(&view(body.unwrap_or(line)));
        if body.is_some() {
            text.push('\n');
        }
    }
    text
}

/// `record` cut to each span of its lines.
fn windows(record: &Record, lines: &[&str], spans: Vec<(usize, usize)>) -> Vec<Record> {
    let base = record.start_line.unwrap_or(1);
    let head = Record {
        source: record.source.clone(),
        blob: record.blob.clone(),
        start_line: None,
        end_line: None,
        text: String::new(),
        value: record.value.clone(),
        omitted_lines: record.omitted_lines,
        text_truncated: record.text_truncated,
    };
    spans
        .into_iter()
        .map(|(start, end)| Record {
            text: lines[start..end].concat(),
            start_line: Some(base + start),
            end_line: Some(base + end - 1),
            ..head.clone()
        })
        .collect()
}

/// Whether a pattern matches something in the lines of `text`, one or many. An
/// empty match counts where a line has room for it: not inside a line's
/// terminator, nor behind the last one, where no line follows (`^$` in
/// `alpha\n`).
fn found(pattern: &Regex, text: &str) -> bool {
    pattern
        .find_iter(text)
        .any(|m| !m.is_empty() || has_room(text, m.start()))
}

/// Whether an empty match at this offset is in a line.
fn has_room(text: &str, at: usize) -> bool {
    let bytes = text.as_bytes();
    let behind = at == bytes.len() && (at == 0 || bytes[at - 1] == b'\n');
    let inside = at > 0 && bytes[at - 1] == b'\r' && bytes.get(at) == Some(&b'\n');
    !behind && !inside
}

/// Whether a match needs more than one line. Blank lines are matched one by
/// one: `^\s*$` on two of them in a row does not select the whole text.
fn across_lines(text: &str) -> bool {
    text.contains('\n') && !text.trim().is_empty()
}
