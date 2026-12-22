use crate::model::{Dataset, GroupOrder, Operation, Record};
use anyhow::{Result, bail, ensure};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

pub fn apply(data: &mut Dataset, operations: &[Operation]) -> Result<()> {
    ensure!(operations.len() <= 32, "at most 32 operations per request");
    for op in operations {
        data.records = transform(std::mem::take(&mut data.records), op)?;
    }
    Ok(())
}

/// What `path` names in `value`. After `project`, a record's keys are the
/// pointers themselves (`{"/status": ...}`): a pointer that resolves nowhere
/// falls back to the literal key, so `--project /status --group /status`
/// works, and a filter on a projected pointer finds it.
pub(crate) fn resolve<'a>(value: &'a Value, path: &str) -> Option<&'a Value> {
    value.pointer(path).or_else(|| value.get(path))
}

/// JSON equality with numbers compared by value: `1`, `1.0` and `1e0` are one
/// number. Digits are compared as written, never through a float, so
/// 9007199254740993 is not 9007199254740992.
pub(crate) fn same_value(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(a), Value::Number(b)) => {
            let (a, b) = (a.to_string(), b.to_string());
            a == b || decimal(&a).is_some_and(|a| decimal(&b) == Some(a))
        }
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same_value(a, b))
        }
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len()
                && a.iter()
                    .all(|(key, a)| b.get(key).is_some_and(|b| same_value(a, b)))
        }
        _ => a == b,
    }
}

/// A JSON number as its sign, its digits without outer zeros and the power of
/// ten of the last one; None when the exponent does not fit.
fn decimal(number: &str) -> Option<(bool, String, i64)> {
    let (negative, number) = match number.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, number),
    };
    let (mantissa, exponent) = number.split_once(['e', 'E']).unwrap_or((number, "0"));
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let all = format!("{whole}{fraction}");
    let digits = all.trim_end_matches('0');
    let zeros = all.len() - digits.len();
    let digits = digits.trim_start_matches('0');
    if digits.is_empty() {
        return Some((false, String::new(), 0));
    }
    let exponent = exponent
        .parse::<i64>()
        .ok()?
        .checked_sub(i64::try_from(fraction.len()).ok()?)?
        .checked_add(i64::try_from(zeros).ok()?)?;
    Some((negative, digits.to_owned(), exponent))
}

fn pointer<'a>(record: &'a Record, path: &str) -> Result<&'a Value> {
    ensure!(
        path.is_empty() || path.starts_with('/'),
        "use a JSON Pointer, e.g. /status"
    );
    record
        .value
        .as_ref()
        .and_then(|v| resolve(v, path))
        .ok_or_else(|| anyhow::anyhow!("missing JSON pointer {path:?} in {}", record.source))
}

fn transform(records: Vec<Record>, op: &Operation) -> Result<Vec<Record>> {
    match op {
        Operation::Search {
            patterns,
            all,
            regex,
            ignore_case,
            context,
        } => Ok(
            crate::search::Search::new(patterns, *all, *regex, *ignore_case, *context)?
                .apply(records),
        ),
        Operation::Filter {
            pointer: path,
            equals,
        } => {
            ensure!(
                path.is_empty() || path.starts_with('/'),
                "use a JSON Pointer"
            );
            let mut out = Vec::new();
            for record in records {
                let value = record
                    .value
                    .as_ref()
                    .ok_or_else(|| anyhow::anyhow!("filter requires JSON records"))?;
                // Missing differs from explicit null, as in RFC 6901.
                if resolve(value, path).is_some_and(|v| same_value(v, equals)) {
                    out.push(record);
                }
            }
            Ok(out)
        }
        Operation::Project { pointers } => {
            ensure!(!pointers.is_empty(), "project needs at least one pointer");
            records
                .into_iter()
                .map(|mut r| {
                    let mut value = serde_json::Map::new();
                    for p in pointers {
                        value.insert(p.clone(), pointer(&r, p)?.clone());
                    }
                    r.value = Some(Value::Object(value));
                    r.text.clear();
                    Ok(r)
                })
                .collect()
        }
        Operation::Count => Ok(vec![Record::derived(json!({"count": records.len()}))]),
        Operation::Group {
            pointer: path,
            order,
        } => {
            let mut groups: BTreeMap<String, (Value, usize)> = BTreeMap::new();
            for record in &records {
                let v = pointer(record, path)?.clone();
                let (_, count) = groups.entry(v.to_string()).or_insert((v, 0));
                *count += 1;
            }
            Ok(group_records(groups, *order))
        }
        Operation::Unique => {
            let mut seen = BTreeSet::new();
            Ok(records
                .into_iter()
                .filter(|r| seen.insert(r.searchable()))
                .collect())
        }
        Operation::Read { start, end } => {
            ensure!(
                *start >= 1 && end >= start,
                "read uses inclusive 1-based start/end"
            );
            let mut out = Vec::new();
            for mut r in records {
                ensure!(r.value.is_none(), "read is for text; use project for JSON");
                let base = r.start_line.unwrap_or(1);
                let lines: Vec<&str> = r.text.split_inclusive('\n').collect();
                let lo = start.saturating_sub(base).min(lines.len());
                let hi = end.saturating_add(1).saturating_sub(base).min(lines.len());
                if lo < hi {
                    r.text = lines[lo..hi].concat();
                    r.start_line = Some(base + lo);
                    r.end_line = Some(base + hi - 1);
                    out.push(r);
                }
            }
            Ok(out)
        }
        Operation::Rank { query } => {
            ensure!(!query.trim().is_empty(), "rank needs a query");
            let terms: BTreeSet<String> = query.split_whitespace().map(str::to_lowercase).collect();
            let mut ranked: Vec<(usize, usize, Record)> = records
                .into_iter()
                .enumerate()
                .map(|(i, r)| {
                    let text = format!("{} {}", r.source, r.searchable()).to_lowercase();
                    let score = terms.iter().filter(|t| text.contains(t.as_str())).count();
                    (score, i, r)
                })
                .collect();
            ranked.sort_by_key(|(score, i, _)| (std::cmp::Reverse(*score), *i));
            Ok(ranked.into_iter().map(|(_, _, r)| r).collect())
        }
    }
}

/// Group records in key order, or by decreasing count with ties in key order.
pub(crate) fn group_records(
    groups: BTreeMap<String, (Value, usize)>,
    order: GroupOrder,
) -> Vec<Record> {
    let mut groups: Vec<(Value, usize)> = groups.into_values().collect();
    if order == GroupOrder::Count {
        // Stable: equal counts keep their key order.
        groups.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
    }
    groups
        .into_iter()
        .map(|(value, count)| Record::derived(json!({"key": value, "count": count})))
        .collect()
}

pub fn validate(request: &crate::model::Request) -> Result<()> {
    ensure!(
        request.version == 1,
        "unsupported request version {}; expected 1",
        request.version
    );
    if let Some(bytes) = request.max_bytes {
        ensure!(
            (1024..=1024 * 1024).contains(&bytes),
            "max_bytes must be 1024..1048576"
        );
    }
    if request.operations.len() > 32 {
        bail!("at most 32 operations");
    }
    Ok(())
}
