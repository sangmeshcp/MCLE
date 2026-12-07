//! Log Analytics tables kept in the telemetry engine: one log group per table, one stream per
//! source (a data collection rule, an instrumentation key). Every workspace reads the same tables.

use mcle_engine_telemetry::{NewEvent, Telemetry, SCOPE};
use mcle_sdk::{CloudError, SandboxId};
use serde_json::{Map, Value};
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

pub const WORKSPACE: &str = "azure-monitor";

pub fn group(table: &str) -> String {
    format!("{WORKSPACE}{SCOPE}{table}")
}

pub fn table_of(group: &str) -> Option<&str> {
    group
        .strip_prefix(WORKSPACE)
        .and_then(|g| g.strip_prefix(SCOPE))
}

/// Nanoseconds since the epoch of an ISO 8601 time: RFC 3339, a date alone, a space before the
/// time, or no offset (UTC).
pub fn parse_time(s: &str) -> Option<i64> {
    let s = s.trim();
    let b = s.as_bytes();
    if b.len() < 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let mut t = if b.len() == 10 {
        format!("{s}T00:00:00Z")
    } else if matches!(b[10], b' ' | b'T' | b't') {
        format!("{}T{}", &s[..10], &s[11..])
    } else {
        return None;
    };
    if t.len() == 16 {
        t.push_str(":00");
    }
    let tail = &t[19.min(t.len())..];
    if !tail.ends_with(['Z', 'z']) && !tail.contains(['+', '-']) {
        t.push('Z');
    }
    OffsetDateTime::parse(&t, &Rfc3339)
        .ok()
        .and_then(|d| i64::try_from(d.unix_timestamp_nanos()).ok())
}

/// `2026-01-02T03:04:05.1234567Z`, with the fraction trimmed of trailing zeros.
pub fn iso(ns: i64) -> String {
    let Ok(t) = OffsetDateTime::from_unix_timestamp_nanos(i128::from(ns)) else {
        return String::new();
    };
    let mut out = format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
        t.year(),
        t.month() as u8,
        t.day(),
        t.hour(),
        t.minute(),
        t.second()
    );
    let frac = t.nanosecond() / 100;
    if frac != 0 {
        let f = format!("{frac:07}");
        out.push('.');
        out.push_str(f.trim_end_matches('0'));
    }
    out.push('Z');
    out
}

/// Appends rows to a table. A row without a valid `TimeGenerated` gets the ingestion time.
pub fn append(
    telemetry: &Telemetry,
    sb: &SandboxId,
    table: &str,
    source: &str,
    rows: Vec<Map<String, Value>>,
) -> Result<usize, CloudError> {
    let now = telemetry.now_ms() * 1_000_000;
    let n = rows.len();
    let events = rows
        .into_iter()
        .map(|mut row| {
            let ns = row
                .get("TimeGenerated")
                .and_then(Value::as_str)
                .and_then(parse_time)
                .unwrap_or(now);
            row.insert("TimeGenerated".into(), Value::from(iso(ns)));
            row.entry("Type").or_insert_with(|| Value::from(table));
            let row = Value::Object(row);
            NewEvent {
                time_ms: ns / 1_000_000,
                message: row.to_string(),
                fields: row,
            }
        })
        .collect();
    telemetry
        .append(sb, &group(table), source, events, true)
        .map_err(|e| CloudError::internal(format!("{e:?}")))?;
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times() {
        let t = parse_time("2026-01-02T03:04:05.5Z");
        assert_eq!(t, parse_time("2026-01-02 03:04:05.5"));
        assert_eq!(t, parse_time("2026-01-02T04:04:05.5+01:00"));
        assert_eq!(t.map(iso).as_deref(), Some("2026-01-02T03:04:05.5Z"));
        assert_eq!(
            parse_time("2026-01-02").map(iso).as_deref(),
            Some("2026-01-02T00:00:00Z")
        );
        assert_eq!(parse_time("200"), None);
        assert_eq!(table_of(&group("AppTraces")), Some("AppTraces"));
    }
}
