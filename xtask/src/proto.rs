//! Vendored `.proto` files: each `specs/<cloud>/proto` tree is compiled into the descriptor set
//! `clouds/<cloud>/gen/descriptors.binpb` (no `protoc`, no network), and diffed by `spec-sync`.

use crate::manifest::root;
use crate::sync::Diff;
use anyhow::{Context, Result};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

fn protos(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            protos(&path, out)?;
        } else if path.extension().is_some_and(|e| e == "proto") {
            out.push(path);
        }
    }
    Ok(())
}

fn compile(include: &Path) -> Result<Vec<u8>> {
    let mut files = Vec::new();
    protos(include, &mut files)?;
    files.sort();
    let mut compiler = protox::Compiler::new([include])?;
    compiler.include_imports(true).include_source_info(false);
    for f in &files {
        compiler
            .open_file(f.strip_prefix(include)?)
            .with_context(|| format!("compiling {}", f.display()))?;
    }
    // Keeps custom options (`google.api.http`), which a `prost-types` round trip would drop.
    Ok(compiler.encode_file_descriptor_set())
}

pub fn run(check: bool, stale: &mut Vec<String>) -> Result<()> {
    let mut clouds: Vec<_> = std::fs::read_dir(root().join("specs"))?
        .filter_map(|e| Some(e.ok()?.file_name().to_string_lossy().into_owned()))
        .collect();
    clouds.sort();
    for cloud in clouds {
        let include = root().join("specs").join(&cloud).join("proto");
        if !include.is_dir() {
            continue;
        }
        let rel = format!("clouds/{cloud}/gen/descriptors.binpb");
        let path = root().join(&rel);
        let bytes = compile(&include)?;
        if std::fs::read(&path).unwrap_or_default() == bytes {
            continue;
        }
        if check {
            stale.push(rel);
        } else {
            std::fs::create_dir_all(path.parent().context("descriptor path")?)?;
            std::fs::write(&path, bytes)?;
            println!("codegen: wrote {rel}");
        }
    }
    Ok(())
}

/// Contract facts of a `.proto` source: `rpc M` and `field Message.name = number`.
fn facts(source: &[u8]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut scopes: Vec<String> = Vec::new();
    let text = String::from_utf8_lossy(source);
    let code: String = text
        .lines()
        .map(|l| l.split("//").next().unwrap_or(""))
        .collect::<Vec<_>>()
        .join("\n");
    for statement in code.split_inclusive(['{', '}', ';']) {
        let body = statement.trim_end_matches(['{', '}', ';']).trim();
        let mut words = body.split_whitespace();
        let first = words.next().unwrap_or_default();
        if statement.ends_with('{') {
            let name = words.next().unwrap_or_default();
            if first == "rpc" {
                out.insert(format!("rpc {}", name.split('(').next().unwrap_or(name)));
            }
            scopes.push(name.to_string());
        } else if statement.ends_with('}') {
            scopes.pop();
        } else if first == "rpc" {
            let name = words.next().unwrap_or_default();
            out.insert(format!("rpc {}", name.split('(').next().unwrap_or(name)));
        } else if let Some((decl, number)) = body.split_once('=') {
            let number = number.split_whitespace().next().unwrap_or_default();
            let name = decl.split_whitespace().last().unwrap_or_default();
            if number.starts_with(|c: char| c.is_ascii_digit()) {
                let scope = scopes.last().cloned().unwrap_or_default();
                out.insert(format!("field {scope}.{name} = {number}"));
            }
        }
    }
    out
}

pub fn diff(old: &[u8], new: &[u8]) -> Diff {
    let (a, b) = (facts(old), facts(new));
    Diff {
        ops_added: b
            .difference(&a)
            .filter_map(|f| f.strip_prefix("rpc ").map(str::to_string))
            .collect(),
        ops_removed: a
            .difference(&b)
            .filter_map(|f| f.strip_prefix("rpc ").map(str::to_string))
            .collect(),
        facts_removed: a
            .difference(&b)
            .filter(|f| f.starts_with("field "))
            .cloned()
            .collect(),
        facts_added: b
            .difference(&a)
            .filter(|f| f.starts_with("field "))
            .cloned()
            .collect(),
        ..Diff::default()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn classifies_proto_changes() {
        let old = b"service S { rpc A(X) returns (Y) {\n option (o) = { get: \"/v1\" }; } }\nmessage X { string name = 1; // string gone = 9;\n int32 n = 2 [deprecated = true]; }";
        let new = b"service S { rpc B(X) returns (Y); }\nmessage X { string name = 1; }";
        let d = super::diff(old, new);
        assert_eq!(d.ops_added, ["B"]);
        assert_eq!(d.ops_removed, ["A"]);
        assert_eq!(d.facts_removed, ["field X.n = 2"]);
        assert!(d.facts_added.is_empty());
    }
}
