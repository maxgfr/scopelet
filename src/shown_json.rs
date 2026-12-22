//! JSON as a view shows it, tied to the source lines it came from.
//!
//! A view prints a JSON record on one line, without the source's spaces, its
//! keys sorted and its numbers as the serializer writes them (`1e400` becomes
//! `1e+400`). Text copied from one is then nowhere in the original, though
//! what it says is.
use serde_json::{Number, Value};

/// Longest original rewritten. The copy and its tokens take up to twenty times
/// the source, and a search must not need more memory than the command whose
/// output it reads; a longer one is searched as it is written, no more.
pub(crate) const MAX_SOURCE: usize = 4 << 20;

/// A rewritten document (or one document per line) and, for each of its
/// tokens in order, where it starts there and in the source.
#[derive(Default)]
pub(crate) struct Shown {
    pub text: String,
    tokens: Vec<(usize, usize)>,
}

impl Shown {
    /// None when `source` is neither JSON nor lines of JSON, or is longer than
    /// `MAX_SOURCE`.
    pub(crate) fn of(source: &str) -> Option<Self> {
        if source.len() > MAX_SOURCE || !source.trim_start().starts_with(['{', '[']) {
            return None;
        }
        let mut shown = Self::default();
        if serde_json::from_str::<serde::de::IgnoredAny>(source).is_ok() {
            Reader { source, at: 0 }.value(&mut shown)?;
            return Some(shown);
        }
        let mut start = 0;
        for line in source.split_inclusive('\n') {
            // The parser bounds how deep a value nests before it is read here.
            if serde_json::from_str::<serde::de::IgnoredAny>(line).is_ok() {
                let mut reader = Reader { source, at: start };
                reader.value(&mut shown)?;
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

    fn append(&mut self, other: &Self) {
        let base = self.text.len();
        self.tokens
            .extend(other.tokens.iter().map(|&(shown, at)| (base + shown, at)));
        self.text.push_str(&other.text);
    }
}

/// Reads JSON already known to be valid.
struct Reader<'s> {
    source: &'s str,
    at: usize,
}

impl Reader<'_> {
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
                let mut entries: Vec<(String, Shown)> = Vec::new();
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
                    let mut entry = Shown::default();
                    entry.token(&Value::from(key.as_str()).to_string(), key_at);
                    entry.text.push(':');
                    self.value(&mut entry)?;
                    entries.push((key, entry));
                }
                entries.sort_by(|a, b| a.0.cmp(&b.0));
                // Of a repeated key a record has the last value only.
                entries.reverse();
                entries.dedup_by(|a, b| a.0 == b.0);
                entries.reverse();
                shown.token("{", start);
                for (i, (_, entry)) in entries.iter().enumerate() {
                    if i > 0 {
                        shown.text.push(',');
                    }
                    shown.append(entry);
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
}
