//! `spec-sync`: refresh vendored specs from upstream, classify what changed, keep what clients
//! may still call.
//!
//! For every `status = "vendored"` entry with a GitHub source, the file is fetched at the
//! upstream default branch head. When its bytes differ, a semantic diff is reported. With
//! `--write` the file and its `ref` are updated; operations that disappeared upstream, and the
//! previous routes of operations whose route changed, are kept by pinning the previous file as a
//! retained spec (`<stem>.<ref12>.json`, listed in the services' `extra_specs`), so clients built
//! against the old contract keep working.

use crate::manifest::{self, root};
use anyhow::{bail, Context, Result};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::Command;

#[derive(Default)]
pub struct Diff {
    pub ops_added: Vec<String>,
    pub ops_removed: Vec<String>,
    pub routes_changed: Vec<String>,
    pub protocol: Option<(String, String)>,
    /// Model facts (members, required members, enum values) only in the old spec.
    pub facts_removed: Vec<String>,
    /// Model facts only in the new spec.
    pub facts_added: Vec<String>,
    /// Shapes (structures, schemas) of the old spec.
    pub old_shapes: BTreeSet<String>,
}

impl Diff {
    /// Changes that can break a client built against either version: removed operations,
    /// changed routes or protocol, removed members or enum values, newly required inputs.
    pub fn breaking(&self) -> Vec<String> {
        let mut out: Vec<String> = self
            .ops_removed
            .iter()
            .map(|o| format!("operation removed: {o}"))
            .collect();
        out.extend(
            self.routes_changed
                .iter()
                .map(|o| format!("route changed: {o}")),
        );
        if let Some((a, b)) = &self.protocol {
            out.push(format!("protocol changed: {a} → {b}"));
        }
        // A member that stopped being required only loosens the contract.
        out.extend(
            self.facts_removed
                .iter()
                .filter(|f| !f.starts_with("required "))
                .map(|f| format!("removed: {f}")),
        );
        // A required member only breaks callers of a shape that already existed.
        out.extend(
            self.facts_added
                .iter()
                .filter(|f| {
                    f.strip_prefix("required ")
                        .and_then(|m| m.split(['.', ' ']).next())
                        .is_some_and(|shape| self.old_shapes.contains(shape))
                })
                .map(|f| format!("added: {f}")),
        );
        out
    }

    pub fn is_empty(&self) -> bool {
        self.ops_added.is_empty()
            && self.ops_removed.is_empty()
            && self.routes_changed.is_empty()
            && self.protocol.is_none()
            && self.facts_removed.is_empty()
            && self.facts_added.is_empty()
    }
}

pub fn diff(format: &str, old: &Value, new: &Value) -> Result<Diff> {
    let a = crate::spec::load(format, old, None)?;
    let b = crate::spec::load(format, new, None)?;
    let ops = |s: &crate::ir::IrService| -> BTreeMap<String, String> {
        s.ops
            .iter()
            .map(|o| (o.name.clone(), format!("{:?}", o.matcher)))
            .collect()
    };
    let (oa, ob) = (ops(&a), ops(&b));
    let (fa, fb) = (facts(format, old), facts(format, new));
    Ok(Diff {
        ops_added: ob
            .keys()
            .filter(|k| !oa.contains_key(*k))
            .cloned()
            .collect(),
        ops_removed: oa
            .keys()
            .filter(|k| !ob.contains_key(*k))
            .cloned()
            .collect(),
        routes_changed: oa
            .iter()
            .filter(|(k, m)| ob.get(*k).is_some_and(|n| n != *m))
            .map(|(k, _)| k.clone())
            .collect(),
        protocol: (a.protocol != b.protocol).then(|| (a.protocol.clone(), b.protocol.clone())),
        facts_removed: fa.difference(&fb).cloned().collect(),
        facts_added: fb.difference(&fa).cloned().collect(),
        old_shapes: fa
            .iter()
            .filter_map(|f| f.strip_prefix("member "))
            .filter_map(|m| m.split('.').next())
            .map(str::to_string)
            .collect(),
    })
}

/// Contract facts of a spec: `member S.M`, `required S.M`, `enum S=V`.
fn facts(format: &str, doc: &Value) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let strs = |v: Option<&Value>| -> Vec<String> {
        v.and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    };
    match format {
        "smithy" => {
            for (id, s) in doc
                .get("shapes")
                .and_then(Value::as_object)
                .into_iter()
                .flatten()
            {
                let name = id.rsplit('#').next().unwrap_or(id);
                for (m, def) in s
                    .get("members")
                    .and_then(Value::as_object)
                    .into_iter()
                    .flatten()
                {
                    let ty = s.get("type").and_then(Value::as_str).unwrap_or_default();
                    if ty == "enum" || ty == "intEnum" {
                        out.insert(format!("enum {name}={m}"));
                        continue;
                    }
                    out.insert(format!("member {name}.{m}"));
                    if def.pointer("/traits/smithy.api#required").is_some() {
                        out.insert(format!("required {name}.{m}"));
                    }
                }
                for v in s
                    .pointer("/traits/smithy.api#enum")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    if let Some(v) = v.get("value").and_then(Value::as_str) {
                        out.insert(format!("enum {name}={v}"));
                    }
                }
            }
        }
        "openapi" => {
            let schemas = doc
                .get("definitions")
                .or_else(|| doc.pointer("/components/schemas"))
                .and_then(Value::as_object);
            for (name, s) in schemas.into_iter().flatten() {
                schema_facts(name, s, &strs, &mut out);
            }
            for (path, item) in doc
                .get("paths")
                .and_then(Value::as_object)
                .into_iter()
                .flatten()
            {
                for (method, op) in item.as_object().into_iter().flatten() {
                    for p in op
                        .get("parameters")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                    {
                        let Some(pn) = p.get("name").and_then(Value::as_str) else {
                            continue;
                        };
                        if p.get("required").and_then(Value::as_bool) == Some(true)
                            && p.get("in").and_then(Value::as_str) != Some("path")
                        {
                            out.insert(format!("required {method} {path} ?{pn}"));
                        }
                    }
                }
            }
        }
        "discovery" => {
            for (name, s) in doc
                .get("schemas")
                .and_then(Value::as_object)
                .into_iter()
                .flatten()
            {
                schema_facts(name, s, &strs, &mut out);
            }
        }
        _ => {}
    }
    out
}

fn schema_facts(
    name: &str,
    s: &Value,
    strs: &dyn Fn(Option<&Value>) -> Vec<String>,
    out: &mut BTreeSet<String>,
) {
    for (p, def) in s
        .get("properties")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
    {
        out.insert(format!("member {name}.{p}"));
        for v in strs(def.get("enum")) {
            out.insert(format!("enum {name}.{p}={v}"));
        }
    }
    for r in strs(s.get("required")) {
        out.insert(format!("required {name}.{r}"));
    }
    for v in strs(s.get("enum")) {
        out.insert(format!("enum {name}={v}"));
    }
}

fn run(cmd: &mut Command) -> Result<Vec<u8>> {
    let out = cmd.output().with_context(|| format!("running {cmd:?}"))?;
    if !out.status.success() {
        bail!(
            "{cmd:?} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(out.stdout)
}

fn head_of(repo: &str) -> Result<String> {
    let out = run(Command::new("git").args(["ls-remote", repo, "HEAD"]))?;
    String::from_utf8_lossy(&out)
        .split_whitespace()
        .next()
        .map(str::to_string)
        .context("empty ls-remote output")
}

fn fetch(repo: &str, sha: &str, path: &str) -> Result<Vec<u8>> {
    let raw = repo.replace("https://github.com/", "https://raw.githubusercontent.com/");
    run(Command::new("curl").args(["-fsSL", "--retry", "3", &format!("{raw}/{sha}/{path}")]))
}

/// Newest release tag (`vX.Y.Z` or `package_X.Y.Z`, no pre-release) of `repo` sharing `current`'s major version.
fn latest_tag(repo: &str, current: &str) -> Result<Option<String>> {
    check_repo_url(repo)?;
    if is_commit_sha(current) {
        return Ok(None);
    }
    if semver(current).is_none() {
        bail!("`tracks_ref` is not a release tag like `v1.2.3` or `package_1.2.3`: {current}");
    }
    let out = run(Command::new("git").args(["ls-remote", "--tags", "--refs", repo]))?;
    let tags: Vec<String> = String::from_utf8_lossy(&out)
        .lines()
        .filter_map(|l| l.split("refs/tags/").nth(1).map(str::to_string))
        .collect();
    Ok(newest_same_major(current, &tags))
}

/// A pinned commit has no release series to compare against.
fn is_commit_sha(r: &str) -> bool {
    r.len() == 40 && r.bytes().all(|b| b.is_ascii_hexdigit())
}

/// `git ls-remote` needs a repository URL; a browser URL into a subtree fails with a confusing error.
fn check_repo_url(repo: &str) -> Result<()> {
    if repo.contains("/tree/") || repo.contains("/blob/") {
        bail!("`tracks` must be a repository URL, not a path inside one: {repo}");
    }
    Ok(())
}

/// Splits `v1.2.3` or `package_1.2.3` into its prefix and release triple.
fn semver(tag: &str) -> Option<(&str, (u64, u64, u64))> {
    let (prefix, version) = tag.split_at(tag.find(|c: char| c.is_ascii_digit())?);
    let mut it = version.split('.').map(|p| p.parse::<u64>().ok());
    let v = (it.next()??, it.next()??, it.next()??);
    it.next().is_none().then_some((prefix, v))
}

/// Go modules change import path on a major bump, so only same-major releases are upgrades.
/// Tags must share `current`'s prefix, so a monorepo's other packages are ignored.
fn newest_same_major(current: &str, tags: &[String]) -> Option<String> {
    let (prefix, cur) = semver(current)?;
    tags.iter()
        .filter_map(|t| semver(t).map(|(p, v)| (p, v, t)))
        .filter(|(p, v, _)| *p == prefix && v.0 == cur.0 && *v > cur)
        .max_by_key(|(_, v, _)| *v)
        .map(|(_, _, t)| t.clone())
}

fn normalize(s: &[u8]) -> String {
    String::from_utf8_lossy(s)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

struct Entry {
    path: String,
    repo: String,
    upstream: String,
    format: String,
    old_ref: String,
    license_file: String,
}

struct Manual {
    path: String,
    source: String,
    /// Client SDK repository and release the excerpt was checked against.
    tracks: Option<(String, String)>,
}

fn entries(lock: &toml::Value) -> (Vec<Entry>, Vec<Manual>) {
    let (mut sync, mut manual) = (vec![], vec![]);
    for s in lock
        .get("spec")
        .and_then(toml::Value::as_array)
        .into_iter()
        .flatten()
    {
        let get = |k: &str| s.get(k).and_then(toml::Value::as_str).unwrap_or_default();
        let source = get("source");
        let parsed = source
            .split_once("/blob/{ref}/")
            .filter(|(r, _)| r.starts_with("https://github.com/"));
        match parsed {
            Some((repo, upstream)) if get("status") == "vendored" && get("retained").is_empty() => {
                sync.push(Entry {
                    path: get("path").into(),
                    repo: repo.into(),
                    upstream: upstream.into(),
                    format: get("format").into(),
                    old_ref: get("ref").into(),
                    license_file: get("license_file").into(),
                })
            }
            _ if !get("retained").is_empty() => {}
            _ => manual.push(Manual {
                path: get("path").into(),
                source: source.into(),
                tracks: (!get("tracks").is_empty())
                    .then(|| (get("tracks").to_string(), get("tracks_ref").to_string())),
            }),
        }
    }
    (sync, manual)
}

/// Sets `key = "value"` in the `[[spec]]` block whose `path` is `path`.
fn set_in_block(lock: &str, path: &str, key: &str, value: &str) -> String {
    let marker = format!("path = \"{path}\"");
    let mut out = String::new();
    for block in lock.split_inclusive("[[") {
        if block.contains(&marker) {
            let replaced: Vec<String> = block
                .lines()
                .map(|l| {
                    if l.starts_with(&format!("{key} = ")) {
                        format!("{key} = \"{value}\"")
                    } else {
                        l.to_string()
                    }
                })
                .collect();
            out.push_str(&replaced.join("\n"));
            if block.ends_with('\n') {
                out.push('\n');
            }
        } else {
            out.push_str(block);
        }
    }
    out
}

/// Pins the previous file as a retained spec and lists it in every service built from `path`.
fn retain(e: &Entry, old: &[u8], lock: &mut String) -> Result<String> {
    let p = Path::new(&e.path);
    let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("spec");
    let rel = p
        .with_file_name(format!(
            "{stem}.{}.json",
            &e.old_ref[..12.min(e.old_ref.len())]
        ))
        .to_string_lossy()
        .into_owned();
    std::fs::write(root().join(&rel), old)?;
    lock.push_str(&format!(
        "\n[[spec]]\npath = \"{rel}\"\nsource = \"{}/blob/{{ref}}/{}\"\nformat = \"{}\"\nref = \"{}\"\nlicense = \"Apache-2.0\"\nlicense_file = \"{}\"\nstatus = \"vendored\"\nretained = \"{}\"\n",
        e.repo, e.upstream, e.format, e.old_ref, e.license_file, e.path
    ));
    for svc in manifest::load_all()? {
        if svc.toml.service.api.spec != e.path {
            continue;
        }
        let file = svc.dir.join("service.toml");
        let text = std::fs::read_to_string(&file)?;
        let mut doc: toml::Table = toml::from_str(&text)?;
        let api = doc
            .get_mut("service")
            .and_then(|s| s.get_mut("api"))
            .and_then(toml::Value::as_table_mut)
            .context("service.api")?;
        let extra = api
            .entry("extra_specs")
            .or_insert_with(|| toml::Value::Array(vec![]));
        if let Some(a) = extra.as_array_mut() {
            if !a.iter().any(|v| v.as_str() == Some(&rel)) {
                a.push(toml::Value::String(rel.clone()));
            }
        }
        let line = format!("spec = \"{}\"", e.path);
        let list: Vec<String> = api["extra_specs"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(|s| format!("\"{s}\"")))
            .collect();
        let extra_line = format!("extra_specs = [{}]", list.join(", "));
        // Edit the text in place so comments and ordering survive.
        let updated = if let Some(start) = text.find("\nextra_specs = [") {
            let end = text[start + 1..]
                .find('\n')
                .map_or(text.len(), |i| start + 1 + i);
            format!("{}\n{extra_line}{}", &text[..start], &text[end..])
        } else {
            text.replacen(&line, &format!("{line}\n{extra_line}"), 1)
        };
        std::fs::write(&file, updated)?;
    }
    Ok(rel)
}

pub fn sync(write: bool, report_path: Option<&str>) -> Result<bool> {
    let lock_path = root().join("specs/specs.lock");
    let mut lock_text = std::fs::read_to_string(&lock_path)?;
    let lock: toml::Value = toml::from_str(&lock_text)?;
    let (todo, manual) = entries(&lock);
    let mut heads: BTreeMap<String, String> = BTreeMap::new();
    let mut report = String::from("# Upstream spec sync\n\n");
    let (mut changed, mut any_breaking) = (0, false);
    for e in &todo {
        if !heads.contains_key(&e.repo) {
            heads.insert(e.repo.clone(), head_of(&e.repo)?);
        }
        let head = heads[&e.repo].clone();
        if head == e.old_ref {
            continue;
        }
        let new = fetch(&e.repo, &head, &e.upstream)?;
        let old = std::fs::read(root().join(&e.path))?;
        if new == old {
            continue;
        }
        changed += 1;
        let parse = |b: &[u8]| serde_json::from_slice::<Value>(b);
        let d = if e.format == "proto" {
            crate::proto::diff(&old, &new)
        } else {
            diff(&e.format, &parse(&old)?, &parse(&new)?)
                .with_context(|| format!("diffing {}", e.path))?
        };
        let breaking = d.breaking();
        report.push_str(&format!(
            "## `{}`\n\n{} → {}{}\n\n",
            e.path,
            &e.old_ref[..12.min(e.old_ref.len())],
            &head[..12],
            if breaking.is_empty() {
                ""
            } else {
                " · **BREAKING**"
            }
        ));
        if !d.ops_added.is_empty() {
            report.push_str(&format!("- operations added: {}\n", d.ops_added.join(", ")));
        }
        let additions = d.facts_added.len()
            - d.facts_added
                .iter()
                .filter(|f| f.starts_with("required "))
                .count();
        if additions > 0 {
            report.push_str(&format!("- {additions} members or enum values added\n"));
        }
        for b in breaking.iter().take(50) {
            report.push_str(&format!("- {b}\n"));
        }
        if breaking.len() > 50 {
            report.push_str(&format!("- … {} more\n", breaking.len() - 50));
        }
        if d.is_empty() {
            report.push_str("- no contract change (documentation or formatting only)\n");
        }
        // The licence must still be the one recorded when the file was first vendored.
        let licence_ok = ["LICENSE", "LICENSE.txt", "LICENSE.md"].iter().any(|f| {
            fetch(&e.repo, &head, f).is_ok_and(|up| {
                std::fs::read(root().join(&e.license_file))
                    .is_ok_and(|local| normalize(&up) == normalize(&local))
            })
        });
        if !licence_ok {
            any_breaking = true;
            report.push_str(
                "- **licence file changed or missing upstream: review before merging**\n",
            );
        }
        any_breaking |= !breaking.is_empty();
        if write {
            if !d.ops_removed.is_empty() || !d.routes_changed.is_empty() {
                let rel = retain(e, &old, &mut lock_text)?;
                report.push_str(&format!(
                    "- removed operations and previous routes stay served from `{rel}` (retained)\n"
                ));
            }
            std::fs::write(root().join(&e.path), &new)?;
            lock_text = set_in_block(&lock_text, &e.path, "ref", &head);
            for svc in manifest::load_all()? {
                if svc.toml.service.api.spec == e.path {
                    let file = svc.dir.join("service.toml");
                    let text = std::fs::read_to_string(&file)?;
                    std::fs::write(
                        &file,
                        text.replace(&format!("@{}", e.old_ref), &format!("@{head}")),
                    )?;
                }
            }
        }
        report.push('\n');
    }
    if changed == 0 {
        report.push_str("All vendored specs match upstream.\n\n");
    }
    let mut latest: BTreeMap<(String, String), Option<String>> = BTreeMap::new();
    let mut behind = String::new();
    for m in &manual {
        let Some(key) = m.tracks.clone() else {
            continue;
        };
        if !latest.contains_key(&key) {
            latest.insert(key.clone(), latest_tag(&key.0, &key.1)?);
        }
        if let Some(new) = &latest[&key] {
            behind.push_str(&format!(
                "- `{}`: {} {} → {new} ({}/compare/{}...{new})\n",
                m.path,
                key.0.trim_start_matches("https://github.com/"),
                key.1,
                key.0,
                key.1
            ));
        }
    }
    if !behind.is_empty() {
        report.push_str("## Excerpts behind their client SDK\n\nRe-verify each excerpt against the new release, then bump `tracks_ref`:\n\n");
        report.push_str(&behind);
        report.push('\n');
    }
    report.push_str("## Not synced automatically\n\nMCLE-authored excerpts; re-verify against the vendor docs:\n\n");
    for m in &manual {
        report.push_str(&format!("- `{}`: {}\n", m.path, m.source));
    }
    if write {
        std::fs::write(&lock_path, &lock_text)?;
    }
    match report_path {
        Some(p) => std::fs::write(p, &report)?,
        None => print!("{report}"),
    }
    println!(
        "spec-sync: {changed} spec(s) changed, {} excerpt(s) behind their client SDK{}",
        behind.lines().count(),
        if any_breaking {
            ", breaking changes found"
        } else {
            ""
        }
    );
    Ok(any_breaking)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn commit_pins_are_not_release_tracked() {
        assert!(is_commit_sha("f86561b919c8bae20918c6f362cea772a674dc56"));
        assert!(!is_commit_sha("azure-cosmos_4.9.0"));
        assert!(!is_commit_sha("0.11.15"));
        assert!(semver("0.11.15").is_some());
    }

    #[test]
    fn tracks_rejects_subtree_urls() {
        assert!(check_repo_url("https://github.com/Azure/azure-sdk-for-python").is_ok());
        assert!(check_repo_url("https://github.com/a/b/tree/main/sdk/x").is_err());
        assert!(check_repo_url("https://github.com/a/b/blob/main/x.py").is_err());
    }

    fn smithy(ops: &[&str], members: Value, required: bool) -> Value {
        let mut shapes = serde_json::Map::new();
        let op_refs: Vec<Value> = ops
            .iter()
            .map(|o| json!({"target": format!("x#{o}")}))
            .collect();
        shapes.insert(
            "x#Svc".into(),
            json!({"type": "service", "operations": op_refs, "traits": {"aws.protocols#awsJson1_1": {}}}),
        );
        for o in ops {
            shapes.insert(
                format!("x#{o}"),
                json!({"type": "operation", "input": {"target": "x#In"}}),
            );
        }
        let mut m = members;
        if required {
            m["Name"]["traits"] = json!({"smithy.api#required": {}});
        }
        shapes.insert("x#In".into(), json!({"type": "structure", "members": m}));
        json!({"smithy": "2.0", "shapes": shapes})
    }

    #[test]
    fn classifies_changes() {
        let old = smithy(
            &["GetThing", "DeleteThing"],
            json!({"Name": {"target": "smithy.api#String"}, "Old": {"target": "smithy.api#String"}}),
            false,
        );
        let new = smithy(
            &["GetThing", "PutThing"],
            json!({"Name": {"target": "smithy.api#String"}}),
            true,
        );
        let d = diff("smithy", &old, &new).unwrap();
        assert_eq!(d.ops_added, ["PutThing"]);
        assert_eq!(d.ops_removed, ["DeleteThing"]);
        let b = d.breaking();
        assert!(b.contains(&"operation removed: DeleteThing".to_string()));
        assert!(b.contains(&"removed: member In.Old".to_string()));
        assert!(b.contains(&"added: required In.Name".to_string()));
        let same = diff("smithy", &old, &old).unwrap();
        assert!(same.is_empty() && same.breaking().is_empty());
    }

    #[test]
    fn picks_newest_same_major_release() {
        let tags: Vec<String> = [
            "v0.103.2",
            "v0.103.6",
            "v0.104.0-beta",
            "v1.0.0",
            "v0.99.9",
            "latest",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        assert_eq!(
            newest_same_major("v0.103.2", &tags).as_deref(),
            Some("v0.103.6")
        );
        assert_eq!(newest_same_major("v1.0.0", &tags), None);
        assert_eq!(newest_same_major("main", &tags), None);
        let pkg: Vec<String> = [
            "azure-cosmos_4.9.0",
            "azure-cosmos_4.10.1",
            "azure-cosmos_5.0.0",
            "azure-core_4.99.0",
            "v4.99.0",
        ]
        .map(String::from)
        .to_vec();
        assert_eq!(
            newest_same_major("azure-cosmos_4.9.0", &pkg).as_deref(),
            Some("azure-cosmos_4.10.1")
        );
    }

    /// Two entries that follow one upstream file would end up the same, losing what the older
    /// one is kept for.
    #[test]
    fn one_entry_follows_each_upstream_file() {
        let lock = std::fs::read_to_string(root().join("specs/specs.lock")).unwrap();
        let mut seen = BTreeMap::new();
        for e in entries(&toml::from_str(&lock).unwrap()).0 {
            if let Some(other) = seen.insert((e.repo, e.upstream), e.path.clone()) {
                panic!(
                    "{other} and {} follow the same file: mark the older one `retained`",
                    e.path
                );
            }
        }
    }

    #[test]
    fn edits_one_lock_block() {
        let lock = "# c\n\n[[spec]]\npath = \"a.json\"\nref = \"1\"\n\n[[spec]]\npath = \"b.json\"\nref = \"1\"\n";
        let out = set_in_block(lock, "b.json", "ref", "2");
        assert_eq!(out, "# c\n\n[[spec]]\npath = \"a.json\"\nref = \"1\"\n\n[[spec]]\npath = \"b.json\"\nref = \"2\"\n");
    }
}
