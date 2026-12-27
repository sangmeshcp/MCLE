//! L3 is what a recording of the real cloud proves (RFC 0019). A scenario under
//! `tests/parity/scenarios` names the cases, `verifies(L3): cloud/service: Op, Op!ErrorCode`,
//! and `tests/parity/<cloud>/<service>.jsonl` is its recording. That the recording passes is
//! checked by the tests of `mcle-cli`.

use crate::manifest::root;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// `op` and the error codes named for it.
type Cases = BTreeMap<String, BTreeSet<String>>;

fn marked(scenarios: &Path, key: &str) -> Cases {
    let mut cases = Cases::new();
    let Ok(entries) = std::fs::read_dir(scenarios) else {
        return cases;
    };
    for entry in entries.flatten() {
        let text = std::fs::read_to_string(entry.path()).unwrap_or_default();
        for line in text.lines() {
            let Some((_, rest)) = line.split_once("verifies(L3):") else {
                continue;
            };
            let Some(ops) = rest
                .trim()
                .strip_prefix(key)
                .and_then(|r| r.strip_prefix(':'))
            else {
                continue;
            };
            for case in ops.split(',').map(str::trim).filter(|c| !c.is_empty()) {
                let mut parts = case.split('!');
                let op = parts.next().unwrap_or_default().to_string();
                cases
                    .entry(op)
                    .or_default()
                    .extend(parts.map(str::to_string));
            }
        }
    }
    cases
}

/// The marked operations the recording proves, and what it lacks for the others.
fn prove(cases: &Cases, recording: &str) -> (BTreeSet<String>, Vec<String>) {
    let calls: Vec<Value> = recording
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();
    let (mut proven, mut lacking) = (BTreeSet::new(), Vec::new());
    for (op, errors) in cases {
        let of: Vec<&Value> = calls.iter().filter(|c| c["op"] == op.as_str()).collect();
        let mut missing = Vec::new();
        if !of
            .iter()
            .any(|c| c["status"].as_u64().is_some_and(|s| s < 300))
        {
            missing.push(format!("{op}: no successful call"));
        }
        for error in errors {
            if !of.iter().any(|c| c["error"] == error.as_str()) {
                missing.push(format!("{op}: no call answered {error}"));
            }
        }
        // An allowance is legitimate; it only keeps the operation below L3.
        let allowed = of
            .iter()
            .any(|c| c["allow"].as_array().is_some_and(|a| !a.is_empty()));
        if missing.is_empty() && !allowed {
            proven.insert(op.clone());
        }
        lacking.extend(missing);
    }
    (proven, lacking)
}

fn read(directory: &Path, cloud: &str, service: &str) -> (BTreeSet<String>, Vec<String>) {
    let cases = marked(&directory.join("scenarios"), &format!("{cloud}/{service}"));
    match std::fs::read_to_string(directory.join(cloud).join(format!("{service}.jsonl"))) {
        Ok(recording) if !cases.is_empty() => prove(&cases, &recording),
        // Not recorded yet: nothing is proven, and nothing is wrong.
        _ => Default::default(),
    }
}

/// The operations of a service that are L3, and the marked cases its recording lacks.
pub fn level3(cloud: &str, service: &str) -> (BTreeSet<String>, Vec<String>) {
    read(&root().join("tests").join("parity"), cloud, service)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cases() -> Cases {
        [
            ("Get".to_string(), BTreeSet::from(["Missing".to_string()])),
            ("Put".to_string(), BTreeSet::new()),
        ]
        .into()
    }

    #[test]
    fn an_operation_needs_success_each_named_error_and_no_allowance() {
        let call = |op: &str, status: u16, rest: &str| {
            format!(r#"{{"op":"{op}","status":{status}{rest}}}"#)
        };
        let get = call("Get", 200, "");
        let missing = call("Get", 404, r#","error":"Missing""#);
        let put = call("Put", 204, "");
        let all = [get.clone(), missing.clone(), put.clone()].join("\n");
        assert_eq!(prove(&cases(), &all).0.len(), 2);

        let (proven, lacking) = prove(&cases(), &[get.clone(), put].join("\n"));
        assert_eq!(proven, BTreeSet::from(["Put".to_string()]));
        assert_eq!(lacking, ["Get: no call answered Missing"]);

        let allowed = call("Put", 204, r#","allow":[{"path":"x","why":"y"}]"#);
        let (proven, lacking) = prove(&cases(), &[get, missing, allowed].join("\n"));
        assert!(lacking.is_empty());
        assert_eq!(proven, BTreeSet::from(["Get".to_string()]));
    }

    #[test]
    fn scenarios_without_a_recording_prove_nothing() {
        let tests = root().join("tests").join("parity");
        assert!(!marked(&tests.join("scenarios"), "aws/sqs").is_empty());
        assert!(read(Path::new("/nonexistent"), "aws", "sqs").0.is_empty());
    }
}
