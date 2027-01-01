//! Running a Logs Insights query over stored events. A query runs to completion when it is
//! started.

mod parse;
mod regex;

use parse::{Column, Command, Expr, Source};
use serde_json::{Map, Value};
use std::cmp::Ordering;
use time::OffsetDateTime;

pub use parse::parse;

/// One event, or one row of statistics: its fields by name.
pub type Row = Map<String, Value>;

pub struct Outcome {
    /// Each row's fields in the order they are shown; rows that are events carry `@ptr`.
    pub rows: Vec<Vec<(String, String)>>,
    pub matched: usize,
}

/// Adds a JSON message's members as fields, nested ones under dotted names.
pub fn discover(row: &mut Row, message: &str) {
    let Some(start) = message.find('{') else {
        return;
    };
    let Ok(Value::Object(doc)) = serde_json::from_str::<Value>(message[start..].trim_end()) else {
        return;
    };
    fn walk(row: &mut Row, name: String, v: Value, depth: usize) {
        if depth > 16 || row.len() >= 200 {
            return;
        }
        match v {
            Value::Object(o) => {
                for (k, v) in o {
                    walk(row, format!("{name}.{k}"), v, depth + 1);
                }
            }
            Value::Array(a) => {
                for (i, v) in a.into_iter().enumerate() {
                    walk(row, format!("{name}.{i}"), v, depth + 1);
                }
            }
            Value::Null => {}
            v => {
                row.entry(name).or_insert(v);
            }
        }
    }
    for (k, v) in doc {
        walk(row, k, v, 0);
    }
}

pub fn timestamp(ms: i64) -> String {
    match OffsetDateTime::from_unix_timestamp_nanos(i128::from(ms) * 1_000_000) {
        Ok(t) => format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}",
            t.year(),
            u8::from(t.month()),
            t.day(),
            t.hour(),
            t.minute(),
            t.second(),
            t.millisecond()
        ),
        Err(_) => ms.to_string(),
    }
}

fn is_time(field: &str) -> bool {
    matches!(field, "@timestamp" | "@ingestionTime")
}

fn text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => match n.as_f64() {
            Some(f) if f.fract() == 0.0 && f.abs() < 9e15 => format!("{f:.0}"),
            _ => n.to_string(),
        },
        other => other.to_string(),
    }
}

fn number(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok().filter(|f: &f64| f.is_finite()),
        Value::Bool(b) => Some(f64::from(u8::from(*b))),
        _ => None,
    }
}

fn num(f: f64) -> Value {
    serde_json::Number::from_f64(f).map_or(Value::Null, Value::Number)
}

/// Numbers compare as numbers, everything else as text.
fn compare(a: &Value, b: &Value) -> Ordering {
    match (number(a), number(b)) {
        (Some(x), Some(y)) => x.total_cmp(&y),
        _ => text(a).cmp(&text(b)),
    }
}

/// Missing values sort last either way.
fn order(a: &Value, b: &Value, descending: bool) -> Ordering {
    match (a.is_null(), b.is_null()) {
        (true, true) => Ordering::Equal,
        (true, false) => Ordering::Greater,
        (false, true) => Ordering::Less,
        _ if descending => compare(b, a),
        _ => compare(a, b),
    }
}

/// The milliseconds in a period such as `5m` or `1h`.
fn period(e: &Expr) -> Option<i64> {
    let token = match e {
        Expr::Field(f) => f.clone(),
        Expr::Str(s) => s.clone(),
        _ => return None,
    };
    let split = token.find(|c: char| !c.is_ascii_digit())?;
    let n: i64 = token[..split].parse().ok().filter(|n| *n > 0)?;
    let unit = match &token[split..] {
        "ms" => 1,
        "s" => 1000,
        "m" => 60_000,
        "h" => 3_600_000,
        "d" => 86_400_000,
        "w" => 7 * 86_400_000,
        _ => return None,
    };
    n.checked_mul(unit)
}

fn truthy(v: &Value) -> bool {
    v.as_bool() == Some(true)
}

fn eval(e: &Expr, row: &Row, group: &[Row]) -> Value {
    let go = |e: &Expr| eval(e, row, group);
    match e {
        Expr::Field(f) => row.get(f).cloned().unwrap_or(Value::Null),
        Expr::Str(s) => Value::String(s.clone()),
        Expr::Num(n) => num(*n),
        Expr::Regex(_) => Value::Null,
        Expr::List(all) => Value::Array(all.iter().map(go).collect()),
        Expr::Not(x) => Value::Bool(!truthy(&go(x))),
        Expr::Negate(x) => number(&go(x)).map_or(Value::Null, |n| num(-n)),
        Expr::Binary(op, left, right) => {
            let a = go(left);
            match *op {
                "and" => return Value::Bool(truthy(&a) && truthy(&go(right))),
                "or" => return Value::Bool(truthy(&a) || truthy(&go(right))),
                "like" => {
                    let hit = !a.is_null()
                        && match right.as_ref() {
                            Expr::Regex(r) => r.is_match(&text(&a)),
                            other => text(&a).contains(&text(&go(other))),
                        };
                    return Value::Bool(hit);
                }
                _ => {}
            }
            let b = go(right);
            if a.is_null() || b.is_null() {
                return match *op {
                    "!=" => Value::Bool(true),
                    "=" | "<" | "<=" | ">" | ">=" | "in" => Value::Bool(false),
                    _ => Value::Null,
                };
            }
            let math = |f: fn(f64, f64) -> f64| match (number(&a), number(&b)) {
                (Some(x), Some(y)) => num(f(x, y)),
                _ => Value::Null,
            };
            match *op {
                "=" => Value::Bool(compare(&a, &b) == Ordering::Equal),
                "!=" => Value::Bool(compare(&a, &b) != Ordering::Equal),
                "<" => Value::Bool(compare(&a, &b) == Ordering::Less),
                "<=" => Value::Bool(compare(&a, &b) != Ordering::Greater),
                ">" => Value::Bool(compare(&a, &b) == Ordering::Greater),
                ">=" => Value::Bool(compare(&a, &b) != Ordering::Less),
                "in" => Value::Bool(
                    b.as_array()
                        .is_some_and(|l| l.iter().any(|x| compare(&a, x) == Ordering::Equal)),
                ),
                "+" => math(|x, y| x + y),
                "-" => math(|x, y| x - y),
                "*" => math(|x, y| x * y),
                "/" => math(|x, y| x / y),
                "%" => math(|x, y| x % y),
                "^" => math(f64::powf),
                _ => Value::Null,
            }
        }
        Expr::Call(name, args) => call(name, args, row, group),
        Expr::Aggregate(name, args) => aggregate(name, args, group),
    }
}

fn call(name: &str, args: &[Expr], row: &Row, group: &[Row]) -> Value {
    if name == "bin" || name == "datefloor" {
        let (time, span) = match name {
            "bin" => (
                row.get("@timestamp").cloned().unwrap_or(Value::Null),
                &args[0],
            ),
            _ => (eval(&args[0], row, group), &args[1]),
        };
        return match (number(&time), period(span)) {
            (Some(t), Some(p)) => num(((t as i64).div_euclid(p) * p) as f64),
            _ => Value::Null,
        };
    }
    let values: Vec<Value> = args.iter().map(|a| eval(a, row, group)).collect();
    let first = values.first().cloned().unwrap_or(Value::Null);
    let blank = |v: &Value| v.is_null() || text(v).trim().is_empty();
    match name {
        "ispresent" => return Value::Bool(!first.is_null()),
        "isempty" => return Value::Bool(first.is_null() || text(&first).is_empty()),
        "isblank" => return Value::Bool(blank(&first)),
        "coalesce" => {
            return values
                .into_iter()
                .find(|v| !v.is_null())
                .unwrap_or(Value::Null)
        }
        "greatest" | "least" => {
            let present = values.into_iter().filter(|v| !v.is_null());
            let found = if name == "greatest" {
                present.max_by(compare)
            } else {
                present.min_by(compare)
            };
            return found.unwrap_or(Value::Null);
        }
        "concat" => {
            return Value::String(
                values
                    .iter()
                    .filter(|v| !v.is_null())
                    .map(text)
                    .collect::<String>(),
            )
        }
        _ => {}
    }
    if first.is_null() {
        return Value::Null;
    }
    let s = text(&first);
    let arg = |i: usize| values.get(i).map(text);
    let n = number(&first);
    match name {
        "abs" => n.map_or(Value::Null, |n| num(n.abs())),
        "ceil" => n.map_or(Value::Null, |n| num(n.ceil())),
        "floor" => n.map_or(Value::Null, |n| num(n.floor())),
        "sqrt" => n.map_or(Value::Null, |n| num(n.sqrt())),
        "log" => n.map_or(Value::Null, |n| num(n.ln())),
        "strlen" => num(s.chars().count() as f64),
        "toupper" => Value::String(s.to_uppercase()),
        "tolower" => Value::String(s.to_lowercase()),
        "trim" | "ltrim" | "rtrim" => {
            let set = arg(1);
            let strip = |c: char| match &set {
                Some(set) => set.contains(c),
                None => c.is_whitespace(),
            };
            Value::String(
                match name {
                    "trim" => s.trim_matches(strip),
                    "ltrim" => s.trim_start_matches(strip),
                    _ => s.trim_end_matches(strip),
                }
                .to_string(),
            )
        }
        "strcontains" => num(f64::from(u8::from(
            arg(1).is_some_and(|needle| s.contains(&needle)),
        ))),
        "replace" => match (arg(1), arg(2)) {
            (Some(from), Some(to)) if !from.is_empty() && to.len() <= 10_000 => {
                Value::String(s.replace(&from, &to))
            }
            _ => Value::String(s),
        },
        "substr" => {
            let from = values.get(1).and_then(number).unwrap_or(0.0).max(0.0) as usize;
            let length = values
                .get(2)
                .and_then(number)
                .map_or(usize::MAX, |n| n.max(0.0) as usize);
            Value::String(s.chars().skip(from).take(length).collect())
        }
        "toMillis" => first,
        "fromMillis" => n.map_or(Value::Null, |n| Value::String(timestamp(n as i64))),
        _ => Value::Null,
    }
}

fn aggregate(name: &str, args: &[Expr], group: &[Row]) -> Value {
    let Some(arg) = args.first() else {
        return num(group.len() as f64);
    };
    let values: Vec<(Value, f64)> = group
        .iter()
        .map(|r| {
            let at = r.get("@timestamp").and_then(number).unwrap_or_default();
            (eval(arg, r, &[]), at)
        })
        .filter(|(v, _)| !v.is_null())
        .collect();
    let numbers = || -> Vec<f64> { values.iter().filter_map(|(v, _)| number(v)).collect() };
    let percentile = |p: f64| {
        let mut n = numbers();
        n.sort_by(f64::total_cmp);
        let rank = ((p / 100.0) * n.len() as f64).ceil().max(1.0) as usize;
        n.get(rank.min(n.len()).saturating_sub(1))
            .map_or(Value::Null, |v| num(*v))
    };
    let pick = |v: Option<&(Value, f64)>| v.map_or(Value::Null, |(v, _)| v.clone());
    match name {
        "count" => num(values.len() as f64),
        "count_distinct" => {
            let set: std::collections::BTreeSet<String> =
                values.iter().map(|(v, _)| text(v)).collect();
            num(set.len() as f64)
        }
        "sum" | "avg" | "stddev" => {
            let n = numbers();
            if n.is_empty() {
                return Value::Null;
            }
            let sum: f64 = n.iter().sum();
            let mean = sum / n.len() as f64;
            match name {
                "sum" => num(sum),
                "avg" => num(mean),
                _ => {
                    num((n.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / n.len() as f64).sqrt())
                }
            }
        }
        "min" => pick(values.iter().min_by(|a, b| compare(&a.0, &b.0))),
        "max" => pick(values.iter().max_by(|a, b| compare(&a.0, &b.0))),
        "sortsFirst" => pick(values.iter().min_by_key(|(v, _)| text(v))),
        "sortsLast" => pick(values.iter().max_by_key(|(v, _)| text(v))),
        "earliest" => pick(values.iter().min_by(|a, b| a.1.total_cmp(&b.1))),
        "latest" => pick(values.iter().max_by(|a, b| a.1.total_cmp(&b.1))),
        "median" => percentile(50.0),
        "pct" => match args.get(1) {
            Some(Expr::Num(p)) => percentile(*p),
            _ => Value::Null,
        },
        _ => Value::Null,
    }
}

fn parse_into(row: &mut Row, from: &str, source: &Source) {
    let Some(value) = row.get(from).map(text) else {
        return;
    };
    match source {
        Source::Pattern(regex) => {
            if let Some(found) = regex.captures(&value) {
                for (name, v) in regex.names.iter().zip(found) {
                    if let Some(v) = v {
                        row.insert(name.clone(), Value::String(v));
                    }
                }
            }
        }
        Source::Glob(parts, names) => {
            let Some(mut rest) = value
                .find(parts[0].as_str())
                .map(|at| &value[at + parts[0].len()..])
            else {
                return;
            };
            let mut found = Vec::new();
            for (i, part) in parts.iter().enumerate().skip(1) {
                // A * at the end of the pattern takes the rest of the value.
                let end = if !part.is_empty() {
                    rest.find(part.as_str())
                } else if i + 1 == parts.len() {
                    Some(rest.len())
                } else {
                    Some(0)
                };
                let Some(end) = end else {
                    return;
                };
                found.push(rest[..end].to_string());
                rest = &rest[end + part.len()..];
            }
            for (name, v) in names.iter().zip(found) {
                row.insert(name.clone(), Value::String(v));
            }
        }
    }
}

/// Runs `commands` over `rows`, keeping at most `limit` rows.
pub fn run(commands: &[Command], mut rows: Vec<Row>, limit: usize) -> Outcome {
    // Newest first, until the query sorts otherwise.
    rows.sort_by_key(|r| std::cmp::Reverse(r.get("@timestamp").and_then(Value::as_i64)));
    let mut columns: Vec<String> = Vec::new();
    let mut display: Option<Vec<String>> = None;
    let mut matched = None;
    let mut events = true;
    let scanned = rows.len();
    let add = |columns: &mut Vec<String>, name: &str| {
        if !columns.iter().any(|c| c == name) {
            columns.push(name.to_string());
        }
    };
    let compute = |rows: &mut Vec<Row>, list: &[Column]| {
        for row in rows.iter_mut() {
            for c in list {
                if !matches!(&c.expr, Expr::Field(f) if *f == c.name) {
                    let v = eval(&c.expr, row, &[]);
                    row.insert(c.name.clone(), v);
                }
            }
        }
    };
    for command in commands {
        match command {
            Command::Fields(list) => {
                compute(&mut rows, list);
                if events {
                    list.iter().for_each(|c| add(&mut columns, &c.name));
                }
            }
            Command::Display(list) => {
                compute(&mut rows, list);
                display = Some(list.iter().map(|c| c.name.clone()).collect());
            }
            Command::Filter(test) => rows.retain(|r| truthy(&eval(test, r, &[]))),
            Command::Parse(from, source) => {
                rows.iter_mut().for_each(|r| parse_into(r, from, source));
            }
            Command::Sort(keys) => rows.sort_by(|a, b| {
                keys.iter()
                    .map(|(k, desc)| order(&eval(k, a, &[]), &eval(k, b, &[]), *desc))
                    .find(|o| o.is_ne())
                    .unwrap_or(Ordering::Equal)
            }),
            Command::Limit(n) => rows.truncate(*n),
            Command::Dedup(keys) => {
                let mut seen = std::collections::BTreeSet::new();
                rows.retain(|r| {
                    let key: Vec<Value> = keys.iter().map(|k| eval(k, r, &[])).collect();
                    key.iter().any(Value::is_null) || seen.insert(Value::Array(key).to_string())
                });
            }
            Command::Stats(values, by) => {
                matched.get_or_insert(rows.len());
                events = false;
                let mut groups: Vec<(Vec<Value>, Vec<Row>)> = Vec::new();
                let mut index = std::collections::HashMap::new();
                for row in rows.drain(..) {
                    let key: Vec<Value> = by.iter().map(|c| eval(&c.expr, &row, &[])).collect();
                    let id = Value::Array(key.clone()).to_string();
                    let at = *index.entry(id).or_insert_with(|| {
                        groups.push((key, Vec::new()));
                        groups.len() - 1
                    });
                    groups[at].1.push(row);
                }
                columns = by.iter().chain(values).map(|c| c.name.clone()).collect();
                display = None;
                for (key, members) in groups {
                    let mut out = Row::new();
                    for (c, v) in by.iter().zip(key) {
                        let time =
                            matches!(&c.expr, Expr::Call(n, _) if n == "bin" || n == "datefloor");
                        let v = match number(&v) {
                            Some(t) if time => Value::String(timestamp(t as i64)),
                            _ => v,
                        };
                        out.insert(c.name.clone(), v);
                    }
                    let empty = Row::new();
                    for c in values {
                        out.insert(c.name.clone(), eval(&c.expr, &empty, &members));
                    }
                    rows.push(out);
                }
            }
        }
    }
    let matched = matched.unwrap_or_else(|| {
        // Without statistics, what the filters left, before any limit.
        let limited = commands
            .iter()
            .any(|c| matches!(c, Command::Limit(_) | Command::Dedup(_)));
        if limited {
            scanned
        } else {
            rows.len()
        }
    });
    rows.truncate(limit);
    if columns.is_empty() && events {
        columns = vec!["@timestamp".into(), "@message".into()];
    }
    let columns = display.unwrap_or(columns);
    let rows = rows
        .iter()
        .map(|row| {
            let mut out: Vec<(String, String)> = columns
                .iter()
                .filter_map(|c| {
                    let v = row.get(c).filter(|v| !v.is_null())?;
                    let shown = match v.as_i64() {
                        Some(ms) if is_time(c) => timestamp(ms),
                        _ => text(v),
                    };
                    Some((c.clone(), shown))
                })
                .collect();
            if let Some(ptr) = row.get("@ptr").filter(|_| events) {
                out.push(("@ptr".into(), text(ptr)));
            }
            out
        })
        .collect();
    Outcome { rows, matched }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn rows() -> Vec<Row> {
        [
            (1000, r#"{"level":"info","ms":5,"user":{"id":"a"}}"#),
            (2000, r#"{"level":"error","ms":50,"user":{"id":"b"}}"#),
            (3000, r#"{"level":"error","ms":150,"user":{"id":"b"}}"#),
            (4000, "plain ERROR from=10.0.0.1 took 7ms"),
        ]
        .iter()
        .map(|(t, m)| {
            let mut r = Row::new();
            r.insert("@timestamp".into(), json!(t));
            r.insert("@message".into(), json!(m));
            discover(&mut r, m);
            r
        })
        .collect()
    }

    fn run_query(q: &str) -> Vec<Vec<(String, String)>> {
        run(&parse(q).unwrap(), rows(), 10_000).rows
    }

    fn cells(q: &str) -> Vec<Vec<String>> {
        run_query(q)
            .into_iter()
            .map(|r| r.into_iter().map(|(_, v)| v).collect())
            .collect()
    }

    #[test]
    fn commands() {
        assert_eq!(
            cells("fields ms | filter level = \"error\" and ms > 100"),
            [["150"]]
        );
        assert_eq!(
            cells(
                "fields user.id as u, ms * 2 as d | filter ispresent(ms) | sort ms asc | limit 1"
            ),
            [["a", "10"]]
        );
        assert_eq!(
            cells("stats count(*), avg(ms), max(ms) by level | sort level asc"),
            [
                vec!["error".to_string(), "2".into(), "100".into(), "150".into()],
                vec!["info".into(), "1".into(), "5".into(), "5".into()],
                vec!["1".into()],
            ]
        );
        assert_eq!(
            cells("filter @message like /(?i)error/ | stats count() as n by bin(1h)"),
            [["1970-01-01 00:00:00.000", "3"]]
        );
        assert_eq!(
            cells(
                r#"parse @message "from=* took *ms" as ip, t | filter ispresent(ip) | display ip, t"#
            ),
            [["10.0.0.1", "7"]]
        );
        assert_eq!(
            cells(r#"parse @message /took (?<t>\d+)ms/ | filter t >= 7 | display t"#),
            [["7"]]
        );
        assert_eq!(
            cells("filter ispresent(level) | dedup level | display level, ms"),
            [["error", "150"], ["info", "5"]]
        );
        assert_eq!(
            cells("filter level in [\"info\"] | display toupper(level) as l"),
            [["INFO"]]
        );
    }

    #[test]
    fn refused() {
        for q in [
            "",
            "pattern @message",
            "fields @message | diff",
            "filter count(*) > 1",
            "fields nope(@message)",
            "filter a like /(?=x)/",
            "fields a |",
            "SOURCE 'x' | fields a",
            "filter a = ((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((1",
        ] {
            assert!(parse(q).is_err(), "{q}");
        }
    }
}
