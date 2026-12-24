//! JSON as a view shows it, tied to the source lines it came from.
//!
//! A view prints a JSON record on one line, without the source's spaces, its
//! keys sorted and its numbers as the serializer writes them (`1e400` becomes
//! `1e+400`). Text copied from one is then nowhere in the original, though
//! what it says is.
use serde_json::{Number, Value};

/// Longest value rewritten. The copy and its tokens take up to twenty times
/// the source, and a search must not need more memory than the command whose
/// output it reads; a longer one is searched as it is written, no more.
pub(crate) const MAX_SOURCE: usize = 4 << 20;
/// Lines of JSON rewritten together in an original longer than that.
const PART: usize = 1 << 20;

/// How far a `Shown` goes: the length of its text, and its number of tokens.
type End = (usize, usize);

/// A rewritten document (or one document per line) and, for each of its
/// tokens in order, where it starts there and in the source.
#[derive(Default)]
pub(crate) struct Shown {
    pub text: String,
    tokens: Vec<(usize, usize)>,
}

/// Whether `source` starts with an object, an array, or a line that is any
/// other JSON value (a JSONL source may hold `null` first).
fn starts_as_json(source: &str) -> bool {
    let source = source.trim_start();
    source.starts_with(['{', '['])
        || source
            .lines()
            .next()
            .is_some_and(|line| serde_json::from_str::<serde::de::IgnoredAny>(line).is_ok())
}

impl Shown {
    /// None when `source` is neither JSON nor lines of JSON, or is longer than
    /// `MAX_SOURCE`.
    pub(crate) fn of(source: &str) -> Option<Self> {
        if source.len() > MAX_SOURCE || !starts_as_json(source) {
            return None;
        }
        let mut shown = Self::default();
        if serde_json::from_str::<serde::de::IgnoredAny>(source).is_ok() {
            Reader::new(source, 0).value(&mut shown)?;
            return Some(shown);
        }
        Self::lines(source)
    }

    /// Hand `each` the original in as many parts as its length asks for, with
    /// the offset where each starts: whole up to `MAX_SOURCE`, or else by lines
    /// of JSON, without those that are longer.
    pub(crate) fn parts(source: &str, mut each: impl FnMut(usize, Self)) {
        if source.len() <= MAX_SOURCE {
            if let Some(shown) = Self::of(source) {
                each(0, shown);
            }
            return;
        }
        if !starts_as_json(source) {
            return;
        }
        let mut part = |range: std::ops::Range<usize>| {
            if range.len() <= MAX_SOURCE
                && let Some(shown) = Self::lines(&source[range.clone()])
            {
                each(range.start, shown);
            }
        };
        let (mut start, mut end) = (0, 0);
        for line in source.split_inclusive('\n') {
            if end > start && end - start + line.len() > PART {
                part(start..end);
                start = end;
            }
            end += line.len();
        }
        part(start..end);
    }

    /// The lines of `source` that are JSON, None without any.
    fn lines(source: &str) -> Option<Self> {
        let mut shown = Self::default();
        let mut start = 0;
        for line in source.split_inclusive('\n') {
            // The parser bounds how deep a value nests before it is read here.
            if serde_json::from_str::<serde::de::IgnoredAny>(line).is_ok() {
                Reader::new(source, start).value(&mut shown)?;
                shown.text.push('\n');
            }
            start += line.len();
        }
        (!shown.text.is_empty()).then_some(shown)
    }

    /// The source offsets of the first and the last token, in source order,
    /// that `range` of the text covers.
    pub(crate) fn source(&self, range: std::ops::Range<usize>) -> (usize, usize) {
        let first = self.tokens.partition_point(|t| t.0 <= range.start);
        let last = self.tokens.partition_point(|t| t.0 < range.end);
        let covered = &self.tokens[first.saturating_sub(1)..last.max(first)];
        let offsets = || covered.iter().map(|t| t.1);
        (
            offsets().min().unwrap_or_default(),
            offsets().max().unwrap_or_default(),
        )
    }

    fn token(&mut self, text: &str, at: usize) {
        self.tokens.push((self.text.len(), at));
        self.text.push_str(text);
    }

    /// Where the next thing written goes.
    fn end(&self) -> End {
        (self.text.len(), self.tokens.len())
    }

    /// Append what `other` holds from one of its ends to another.
    fn append(&mut self, other: &Self, from: End, to: End) {
        let base = self.text.len();
        let tokens = other.tokens[from.1..to.1].iter();
        self.tokens
            .extend(tokens.map(|&(shown, at)| (base + shown - from.0, at)));
        self.text.push_str(&other.text[from.0..to.0]);
    }
}

/// Reads JSON already known to be valid.
struct Reader<'s> {
    source: &'s str,
    at: usize,
    /// The entries of the object being sorted, one buffer for them all: a copy
    /// per level of nesting would take that many times the memory.
    unsorted: Shown,
}

impl<'s> Reader<'s> {
    fn new(source: &'s str, at: usize) -> Self {
        Self {
            source,
            at,
            unsorted: Shown::default(),
        }
    }

    fn peek(&mut self) -> Option<u8> {
        let rest = &self.source.as_bytes()[self.at..];
        self.at += rest.iter().take_while(|b| b.is_ascii_whitespace()).count();
        self.source.as_bytes().get(self.at).copied()
    }

    /// The end of the string that starts here, behind its closing quote.
    fn string(&self) -> usize {
        let bytes = self.source.as_bytes();
        let mut at = self.at + 1;
        while let Some(&byte) = bytes.get(at) {
            match byte {
                b'"' => return at + 1,
                b'\\' => at += 2,
                _ => at += 1,
            }
        }
        bytes.len()
    }

    fn value(&mut self, shown: &mut Shown) -> Option<()> {
        let start = {
            self.peek()?;
            self.at
        };
        match self.peek()? {
            b'{' => {
                self.at += 1;
                shown.token("{", start);
                let first = shown.end();
                // The keys, and where each entry starts and ends in `shown`.
                let mut entries: Vec<(String, End, End)> = Vec::new();
                while self.peek()? != b'}' {
                    if self.peek()? == b',' {
                        self.at += 1;
                        self.peek()?;
                    }
                    let (key_at, end) = (self.at, self.string());
                    let key: String = serde_json::from_str(self.source.get(key_at..end)?).ok()?;
                    self.at = end;
                    self.peek()?;
                    self.at += 1; // the colon
                    if !entries.is_empty() {
                        shown.text.push(',');
                    }
                    let from = shown.end();
                    shown.token(&Value::from(key.as_str()).to_string(), key_at);
                    shown.text.push(':');
                    self.value(shown)?;
                    entries.push((key, from, shown.end()));
                }
                if !entries.is_sorted_by(|a, b| a.0 < b.0) {
                    entries.sort_by(|a, b| a.0.cmp(&b.0));
                    // Of a repeated key a record has the last value only.
                    entries.reverse();
                    entries.dedup_by(|a, b| a.0 == b.0);
                    entries.reverse();
                    self.unsorted.text.clear();
                    self.unsorted.tokens.clear();
                    self.unsorted.append(shown, first, shown.end());
                    shown.text.truncate(first.0);
                    shown.tokens.truncate(first.1);
                    let from_first = |at: End| (at.0 - first.0, at.1 - first.1);
                    for (i, (_, from, to)) in entries.iter().enumerate() {
                        if i > 0 {
                            shown.text.push(',');
                        }
                        shown.append(&self.unsorted, from_first(*from), from_first(*to));
                    }
                }
                shown.token("}", self.at);
                self.at += 1;
            }
            b'[' => {
                self.at += 1;
                shown.token("[", start);
                while self.peek()? != b']' {
                    if self.peek()? == b',' {
                        self.at += 1;
                        shown.text.push(',');
                    }
                    self.value(shown)?;
                }
                shown.token("]", self.at);
                self.at += 1;
            }
            b'"' => {
                self.at = self.string();
                let text: String = serde_json::from_str(self.source.get(start..self.at)?).ok()?;
                shown.token(&Value::from(text).to_string(), start);
            }
            _ => {
                let rest = &self.source[start..];
                let length = rest
                    .find(|c: char| c.is_ascii_whitespace() || ",]}".contains(c))
                    .unwrap_or(rest.len());
                self.at += length;
                let word = &rest[..length];
                match serde_json::from_str::<Number>(word) {
                    Ok(number) => shown.token(&number.to_string(), start),
                    Err(_) => shown.token(word, start),
                }
            }
        }
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_document_reads_as_the_serializer_writes_it() {
        for source in [
            r#"{"b": 1E400, "a" : [ 1.0, -0, true, null, "\u00e9\n\"x" ], "": {}}"#,
            "[]",
            " {\n \"z\": {\"y\": 2, \"x\": [ [ ], { } ]},\n \"é\": \"a:b,c\"\n}\n",
            r#"[1, 12345678901234567890123, 0.10000000000000001, 1e2]"#,
            r#"{"b": 1, "a": {"x": 1, "x": [2]}, "b": 2, "c": 3, "b": 1.50}"#,
        ] {
            let value: Value = serde_json::from_str(source).unwrap();
            assert_eq!(Shown::of(source).unwrap().text, value.to_string());
        }
        assert!(Shown::of("plain text").is_none());
        assert!(Shown::of("[broken\nlines").is_none());
        let lines = Shown::of("{\"b\": 1, \"a\": 2}\nnot json\n{\"c\": 3}\n").unwrap();
        assert_eq!(lines.text, "{\"a\":2,\"b\":1}\n{\"c\":3}\n");
        let at = lines.text.find("\"c\"").unwrap();
        let source = "{\"b\": 1, \"a\": 2}\nnot json\n".len();
        assert_eq!(lines.source(at..at + 5), (source + 1, source + 6));
        // One too long to be rewritten in a bounded memory is not.
        let long = |length: usize| format!("[1{}]", " ".repeat(length - 3));
        assert_eq!(Shown::of(&long(MAX_SOURCE)).unwrap().text, "[1]");
        assert!(Shown::of(&long(MAX_SOURCE + 1)).is_none());
    }

    #[test]
    fn a_long_original_is_read_by_its_lines_of_json() {
        let record = |i: usize| format!("{{\"b\": {i}, \"a\": \"{}\"}}\n", "x".repeat(1000));
        let mut source: String = (0..5000).map(record).collect();
        // Too long to be rewritten, between lines that are not.
        let long = format!("[1{}]\n", " ".repeat(MAX_SOURCE));
        source.push_str(&long);
        source.push_str("{\"d\": 1, \"c\": 2}\n");
        assert!(source.len() > 2 * MAX_SOURCE);
        let mut count = 0;
        let mut found = Vec::new();
        Shown::parts(&source, |start, shown| {
            count += shown.text.lines().count();
            assert!(shown.text.len() <= PART);
            for needle in ["\"b\":4999}", "{\"c\":2,\"d\":1}"] {
                if let Some(at) = shown.text.find(needle) {
                    let (first, last) = shown.source(at..at + needle.len());
                    found.push((start + first, start + last));
                }
            }
        });
        assert_eq!(count, 5001);
        let [(b, _), (_, end)] = found[..] else {
            panic!("{found:?}");
        };
        assert!(source[b..].starts_with("\"b\": 4999"));
        assert_eq!(end, source.len() - 2);
        Shown::parts(&long, |_, _| panic!("one long line"));
    }

    #[test]
    fn nested_objects_are_sorted_at_every_level() {
        let mut source = r#"{"b": [3, {"d": 4, "c": 5}], "a": 1}"#.to_owned();
        for _ in 0..60 {
            source = format!(
                r#"{{"z": 0, "m": {source}, "a": [{source_len}], "m2": 1}}"#,
                source_len = source.len()
            );
        }
        let value: Value = serde_json::from_str(&source).unwrap();
        let shown = Shown::of(&source).unwrap();
        assert_eq!(shown.text, value.to_string());
        let at = shown.text.find("\"c\":5").unwrap();
        let (first, last) = shown.source(at..at + 5);
        assert_eq!(&source[first..=last], "\"c\": 5");
    }
}
