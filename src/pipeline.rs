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
            a == b || decimal(&a) == decimal(&b)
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
/// ten of the last one, written out: two numbers of the same value give the
/// same three.
fn decimal(number: &str) -> (bool, String, String) {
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
        return (false, String::new(), String::new());
    }
    let exponent = sum(exponent, zeros as i128 - fraction.len() as i128);
    (negative, digits.to_owned(), exponent)
}

/// `integer` (an optional sign, then digits, as many as there are) plus `by`, a
/// difference of lengths.
fn sum(integer: &str, by: i128) -> String {
    let (sign, digits) = match integer.strip_prefix('-') {
        Some(digits) => ("-", digits),
        None => ("", integer.strip_prefix('+').unwrap_or(integer)),
    };
    let digits = digits.trim_start_matches('0');
    // Up to 30 digits both fit; beyond, `by` cannot change the sign.
    if digits.len() <= 30 {
        let size: i128 = digits.parse().unwrap_or(0);
        let value = if sign.is_empty() { size } else { -size };
        return (value + by).to_string();
    }
    let mut carry = if sign.is_empty() { by } else { -by };
    let mut digits = digits.as_bytes().to_vec();
    for digit in digits.iter_mut().rev() {
        if carry == 0 {
            break;
        }
        let value = i128::from(*digit - b'0') + carry;
        *digit = b'0' + value.rem_euclid(10) as u8;
        carry = value.div_euclid(10);
    }
    let digits: String = digits.into_iter().map(char::from).collect();
    let carried = if carry == 0 {
        String::new()
    } else {
        carry.to_string()
    };
    format!(
        "{sign}{}",
        format!("{carried}{digits}").trim_start_matches('0')
    )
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
        Operation::Count {} => Ok(vec![Record::derived(json!({"count": records.len()}))]),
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
        Operation::Unique {} => {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_are_equal_when_their_values_are() {
        let nines = "9".repeat(60);
        let one_more = format!("1{}", "0".repeat(60));
        let same = |a: &str, b: &str| {
            let (a, b): (Value, Value) = (
                serde_json::from_str(a).unwrap(),
                serde_json::from_str(b).unwrap(),
            );
            assert_eq!(same_value(&a, &b), same_value(&b, &a));
            same_value(&a, &b)
        };
        for (a, b) in [
            ("1", "1.0"),
            ("1", "1e0"),
            ("-1.50", "-15e-1"),
            ("0", "-0.0e99999999999999999999999"),
            ("10e9223372036854775807", "1e9223372036854775808"),
            ("0.1e-9223372036854775808", "1e-9223372036854775809"),
            ("1e+00000000000000000000000000000000000000005", "100000"),
            ("0.001e3", "1"),
            // Carries and borrows through every digit, and across zero.
            (&format!("10e{nines}"), &format!("1e{one_more}")),
            (&format!("0.1e{one_more}"), &format!("1e{nines}")),
            (&format!("0.1e-{nines}"), &format!("1e-{one_more}")),
            (&format!("10e-{one_more}"), &format!("1e-{nines}")),
            ("100e-1", "10"),
            ("0.01e1", "1e-1"),
        ] {
            assert!(same(a, b), "{a} is {b}");
        }
        for (a, b) in [
            ("9007199254740993", "9007199254740992"),
            ("1", "-1"),
            ("1e9223372036854775807", "1e9223372036854775808"),
            ("1e9223372036854775808", "1e-9223372036854775808"),
            (&format!("1e{nines}"), &format!("1e{one_more}")),
            (&format!("1e{nines}"), &format!("1e-{nines}")),
        ] {
            assert!(!same(a, b), "{a} is not {b}");
        }
    }
}
