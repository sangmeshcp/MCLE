use crate::manifest::{root, ServiceEntry};
use std::collections::BTreeMap;
use std::path::Path;

fn files(dir: &Path, ext: &str, out: &mut Vec<std::path::PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            files(&p, ext, out);
        } else if p.extension().is_some_and(|x| x == ext) {
            out.push(p);
        }
    }
}

fn level_rank(l: &str) -> u8 {
    l.trim_start_matches('L').parse().unwrap_or(0)
}

fn parse_line(line: &str) -> Option<(String, &str)> {
    let i = line.find("verifies(")?;
    let rest = &line[i + "verifies(".len()..];
    let close = rest.find(')')?;
    let level = rest[..close].trim().to_string();
    let after = rest[close + 1..].trim_start().strip_prefix(':')?.trim();
    Some((level, after))
}

pub fn verified(entry: &ServiceEntry) -> BTreeMap<String, String> {
    let mut out: BTreeMap<String, String> = BTreeMap::new();
    let mut put = |op: &str, lvl: &str| {
        let op = op.trim().to_string();
        if op.is_empty() {
            return;
        }
        // Only a recording proves L3.
        let lvl = if level_rank(lvl) > 2 { "L2" } else { lvl };
        let e = out.entry(op).or_insert_with(|| lvl.to_string());
        if level_rank(lvl) > level_rank(e) {
            *e = lvl.to_string();
        }
    };
    let key = format!("{}/{}:", entry.toml.service.cloud, entry.toml.service.name);
    let mut rs = Vec::new();
    files(&entry.dir.join("tests"), "rs", &mut rs);
    for f in rs {
        for line in std::fs::read_to_string(&f).unwrap_or_default().lines() {
            if let Some((lvl, ops)) = parse_line(line) {
                let ops = ops.strip_prefix(key.as_str()).unwrap_or(ops);
                ops.split(',').for_each(|o| put(o, &lvl));
            }
        }
    }
    // SDK tests and Terraform fixtures (run with the official providers by tests/terraform/run.py,
    // which checks each fixture's markers against the operations it actually called).
    let mut py = Vec::new();
    files(&root().join("tests").join("sdk"), "py", &mut py);
    files(&root().join("tests").join("terraform"), "tf", &mut py);
    for f in py {
        for line in std::fs::read_to_string(&f).unwrap_or_default().lines() {
            if let Some((lvl, rest)) = parse_line(line) {
                if let Some(ops) = rest.strip_prefix(&key) {
                    ops.split(',').for_each(|o| put(o, &lvl));
                }
            }
        }
    }
    let service = &entry.toml.service;
    for op in crate::fixtures::level3(&service.cloud, &service.name).0 {
        out.insert(op, "L3".to_string());
    }
    out
}

/// Operations of a service that a test with an official SDK proves, by level.
pub fn sdk_verified(entry: &ServiceEntry) -> BTreeMap<String, String> {
    let key = format!("{}/{}:", entry.toml.service.cloud, entry.toml.service.name);
    let mut py = Vec::new();
    files(&root().join("tests").join("sdk"), "py", &mut py);
    let mut out: BTreeMap<String, String> = BTreeMap::new();
    for f in py {
        for line in std::fs::read_to_string(&f).unwrap_or_default().lines() {
            let Some((level, rest)) = parse_line(line) else {
                continue;
            };
            for op in rest.strip_prefix(&key).unwrap_or_default().split(',') {
                let best = out.entry(op.trim().to_string()).or_default();
                if level_rank(&level) > level_rank(best) {
                    *best = level.clone();
                }
            }
        }
    }
    out
}

/// The `cloud/service` of each marker in a file outside a service's own directory.
pub fn marked_services(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|l| parse_line(l)?.1.split_once(':'))
        .map(|(service, _)| service.trim().to_string())
        .collect()
}

pub fn satisfies(have: Option<&String>, need: &str) -> bool {
    have.is_some_and(|h| level_rank(h) >= level_rank(need))
}
