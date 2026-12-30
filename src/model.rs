use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, clap::ValueEnum, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    #[default]
    Default,
    Ultra,
}

impl Mode {
    pub fn budget(self) -> usize {
        match self {
            Self::Default => 16 * 1024,
            Self::Ultra => 4 * 1024,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub version: u32,
    pub source: Source,
    #[serde(default)]
    pub operations: Vec<Operation>,
    #[serde(default)]
    pub mode: Mode,
    pub max_bytes: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Source {
    Repo {
        path: String,
        #[serde(default)]
        include: Vec<String>,
        #[serde(default)]
        exclude: Vec<String>,
    },
    File {
        path: String,
        #[serde(default)]
        format: Format,
    },
    Code {
        path: String,
        #[serde(default)]
        symbol: Option<String>,
        #[serde(default)]
        relation: CodeRelation,
    },
    Url {
        url: String,
    },
    Document {
        path: String,
    },
    Artifact {
        id: String,
    },
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, clap::ValueEnum, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    #[default]
    Text,
    Json,
    Jsonl,
}

#[derive(Clone, Copy, Debug, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CodeRelation {
    #[default]
    Definitions,
    Callers,
    Impact,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Operation {
    Search {
        patterns: Vec<String>,
        #[serde(default)]
        all: bool,
        #[serde(default)]
        regex: bool,
        /// Match without regard to case (Unicode simple case folding).
        #[serde(default)]
        ignore_case: bool,
        #[serde(default = "default_context")]
        context: usize,
    },
    Filter {
        pointer: String,
        equals: Value,
    },
    Project {
        pointers: Vec<String>,
    },
    Count {},
    Group {
        pointer: String,
        /// `key` (default) sorts groups by key; `count` by decreasing count,
        /// then key.
        #[serde(default)]
        order: GroupOrder,
    },
    Unique {},
    Read {
        start: usize,
        end: usize,
    },
    Rank {
        query: String,
    },
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum GroupOrder {
    #[default]
    Key,
    Count,
}

fn default_context() -> usize {
    3
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct Record {
    pub source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blob: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_line: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_line: Option<usize>,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub text: String,
    #[serde(
        default,
        deserialize_with = "written",
        skip_serializing_if = "Option::is_none"
    )]
    pub value: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub omitted_lines: Option<usize>,
    /// The displayed text stops inside a line; exact bytes stay in `blob`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub text_truncated: bool,
}

/// A value that is written, `null` included: only a record without one has none.
fn written<'de, D: serde::Deserializer<'de>>(from: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(from).map(Some)
}

fn is_false(value: &bool) -> bool {
    !*value
}

impl Record {
    pub fn derived(value: Value) -> Self {
        Self {
            source: "computed".into(),
            blob: None,
            start_line: None,
            end_line: None,
            text: String::new(),
            value: Some(value),
            omitted_lines: None,
            text_truncated: false,
        }
    }

    pub fn searchable(&self) -> String {
        self.searchable_ref().into_owned()
    }

    pub fn searchable_ref(&self) -> std::borrow::Cow<'_, str> {
        match &self.value {
            Some(value) => std::borrow::Cow::Owned(value.to_string()),
            None => std::borrow::Cow::Borrowed(&self.text),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Snapshot {
    pub source: String,
    pub blob: String,
    pub bytes: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local_path: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Dataset {
    pub schema_version: u32,
    pub scan_complete: bool,
    pub examined: usize,
    pub skipped: BTreeMap<String, usize>,
    pub notes: Vec<String>,
    pub snapshots: Vec<Snapshot>,
    pub records: Vec<Record>,
}

/// Where the records of a schema-2 artifact come from: they are parsed again
/// from the original blob instead of being stored a second time.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct RecordsRef {
    pub blob: String,
    pub format: Format,
    pub source: String,
}

/// A saved dataset of schema 2: the metadata of `Dataset` and a reference to
/// its records. The artifact ID is the SHA-256 of this exact JSON, which
/// names the blob, so the reference is as immutable as a record copy.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DatasetRef {
    pub schema_version: u32,
    pub scan_complete: bool,
    pub examined: usize,
    pub skipped: BTreeMap<String, usize>,
    pub notes: Vec<String>,
    pub snapshots: Vec<Snapshot>,
    pub records_from: RecordsRef,
}

impl DatasetRef {
    /// The dataset's metadata with records replaced by their source.
    pub fn new(data: &Dataset, records_from: RecordsRef) -> Self {
        Self {
            schema_version: 2,
            scan_complete: data.scan_complete,
            examined: data.examined,
            skipped: data.skipped.clone(),
            notes: data.notes.clone(),
            snapshots: data.snapshots.clone(),
            records_from,
        }
    }
}

impl Default for Dataset {
    fn default() -> Self {
        Self {
            schema_version: 1,
            scan_complete: true,
            examined: 0,
            skipped: BTreeMap::new(),
            notes: Vec::new(),
            snapshots: Vec::new(),
            records: Vec::new(),
        }
    }
}

/// Reason under which `skipped` counts values a repeated JSON key replaced.
pub(crate) const REPEATED_KEYS: &str = "repeated_keys";

impl Dataset {
    pub fn skip(&mut self, reason: &str) {
        *self.skipped.entry(reason.into()).or_default() += 1;
    }

    /// Values that a repeated key replaced when a JSON source was parsed: the
    /// records cannot show them, so no view of them is complete.
    pub(crate) fn repeated_keys(&mut self, dropped: usize) {
        if dropped > 0 {
            *self.skipped.entry(REPEATED_KEYS.into()).or_default() += dropped;
            self.incomplete("Some JSON objects repeat a key: records have its last value only. The original has them all (expand BLOB --raw, or --find).".into());
        }
    }

    pub fn incomplete(&mut self, note: String) {
        self.scan_complete = false;
        // The full record of omissions lives in snapshots and skipped counts;
        // a reason is said once, so one that repeats per file cannot fill
        // the cap and push out the reasons after it.
        if self.notes.len() < 16 && !self.notes.contains(&note) {
            self.notes.push(note);
        }
    }
}
