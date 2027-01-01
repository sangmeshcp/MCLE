//! Keeps the release pinned in install snippets, and the test libraries' versions, in step.

use crate::manifest::root;
use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};

/// The release the documentation and connectors install. It must already be published.
const DOC_RELEASE: &str = "v0.2.0";

/// The test libraries other than the Python one, and what precedes each one's version. Publishing
/// stamps the release's version on the Python package; these carry its placeholder until they
/// are published too.
const LIBRARY_VERSIONS: &[(&str, &str)] = &[
    ("integrations/java/pom.xml", "<version>"),
    ("integrations/java/mcle-testing/pom.xml", "<version>"),
    (
        "integrations/java/mcle-testing-testcontainers/pom.xml",
        "<version>",
    ),
    ("integrations/dotnet/Directory.Build.props", "<Version>"),
    ("integrations/node/package.json", "\"version\": \""),
    (
        "integrations/node/testcontainers/package.json",
        "\"version\": \"",
    ),
    (
        "integrations/node/testcontainers/package.json",
        "\"mcle-testing\": \"",
    ),
];

/// The text after the first `marker`, up to the closing quote or tag.
fn version_after<'a>(text: &'a str, marker: &str) -> Option<&'a str> {
    let (_, rest) = text.split_once(marker)?;
    rest.split(['"', '<']).next()
}

fn check_library_versions() -> Result<()> {
    let read =
        |file: &str| std::fs::read_to_string(root().join(file)).with_context(|| file.to_string());
    let python = read("integrations/python/pyproject.toml")?;
    let want = version_after(&python, "\nversion = \"").context("no version in pyproject.toml")?;
    for &(file, marker) in LIBRARY_VERSIONS {
        let got = version_after(&read(file)?, marker).map(str::to_string);
        if got.as_deref() != Some(want) {
            bail!("{file}: version {got:?} differs from integrations/python ({want})");
        }
    }
    Ok(())
}

/// Text that precedes a pinned release, and whether it takes the tag (`v0.1.0`) or the
/// version (`0.1.0`).
const PINS: &[(&str, bool)] = &[
    ("releases/download/", true),
    ("TAG=", true),
    ("/mcle:", false),
    ("mcle-", false),
    ("--version ", true),
    ("version: v", false),
    ("MCLE_TAG: ", true),
    ("MCLE_VERSION: \"", false),
    ("MCLE_VERSION:-", false),
    ("appVersion: \"", false),
    ("tag=${1:-", true),
    ("version=${1:-", false),
];

fn pinned_versions(text: &str) -> Vec<(usize, String, bool)> {
    let mut found = Vec::new();
    for (n, line) in text.lines().enumerate() {
        for &(marker, is_tag) in PINS {
            for (at, _) in line.match_indices(marker) {
                let rest = &line[at + marker.len()..];
                let version = rest.strip_prefix('v').unwrap_or(rest);
                if !version.starts_with(|c: char| c.is_ascii_digit()) {
                    continue;
                }
                let end = if is_tag {
                    rest.find(|c: char| !(c.is_ascii_alphanumeric() || ".-".contains(c)))
                } else {
                    // An archive name continues with `-<target>`; only `-rc.N` belongs to it.
                    let plain = rest
                        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
                        .unwrap_or(rest.len());
                    let rc = rest[plain..].strip_prefix("-rc.").map_or(0, |r| {
                        4 + r.find(|c: char| !c.is_ascii_digit()).unwrap_or(r.len())
                    });
                    Some(plain + rc)
                };
                let pin = rest[..end.unwrap_or(rest.len())].trim_end_matches('.');
                // A bare number is a port (`http://mcle:4700`).
                if pin.contains('.') {
                    found.push((n + 1, pin.to_string(), is_tag));
                }
            }
        }
    }
    found
}

fn collect(dir: &Path, wanted: &[&str], out: &mut Vec<PathBuf>) -> Result<()> {
    for entry in std::fs::read_dir(dir).with_context(|| dir.display().to_string())? {
        let path = entry?.path();
        // Decision records name the releases they were written about. The others hold what
        // package managers and builds put there.
        if path.is_dir()
            && !["decisions", "node_modules", "target"]
                .iter()
                .any(|d| path.ends_with(d))
        {
            collect(&path, wanted, out)?;
        } else if path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| wanted.contains(&e))
        {
            out.push(path);
        }
    }
    Ok(())
}

pub fn run() -> Result<()> {
    check_library_versions()?;
    let mut files = vec![
        root().join("README.md"),
        root().join("install.sh"),
        root().join(".github/workflows/connectors.yml"),
    ];
    collect(&root().join("docs"), &["md"], &mut files)?;
    for dir in ["action", "integrations", "packaging"] {
        collect(&root().join(dir), &["md", "yml", "yaml", "sh"], &mut files)?;
    }
    let mut wrong = Vec::new();
    for file in files {
        for (line, pin, is_tag) in pinned_versions(&std::fs::read_to_string(&file)?) {
            let want = if is_tag {
                DOC_RELEASE
            } else {
                DOC_RELEASE.trim_start_matches('v')
            };
            if pin != want {
                wrong.push(format!(
                    "{}:{line}: pins {pin}, expected {want}",
                    file.display()
                ));
            }
        }
    }
    if !wrong.is_empty() {
        bail!(
            "documented release pins differ from DOC_RELEASE (xtask/src/pins.rs):\n{}",
            wrong.join("\n")
        );
    }
    let bazel = std::fs::read_to_string(root().join("integrations/bazel/extensions.bzl"))?;
    let got = version_after(&bazel, "_VERSION = \"");
    if got != Some(DOC_RELEASE.trim_start_matches('v')) {
        bail!("integrations/bazel/extensions.bzl: release {got:?} differs from {DOC_RELEASE}");
    }
    println!("doc pins: ok ({DOC_RELEASE})");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_library_versions() {
        let pom = "<modelVersion>4.0.0</modelVersion><version>0.1.0</version>";
        assert_eq!(version_after(pom, "<version>"), Some("0.1.0"));
        let json = "{ \"version\": \"0.2.0\" }";
        assert_eq!(version_after(json, "\"version\": \""), Some("0.2.0"));
        assert_eq!(version_after(json, "<Version>"), None);
    }

    #[test]
    fn finds_tags_and_versions() {
        let text = "curl https://x/releases/download/v0.1.0-rc.6/mcle-0.1.0-x86_64.tar.gz\n\
                    TAG=v0.2.0\n\
                    docker run ghcr.io/o/mcle:0.1.0-rc.2.\n\
                    http://x/mcle:4700/ mcle-report mcle-${TARGET} releases/download/${TAG}/";
        let got: Vec<_> = pinned_versions(text)
            .into_iter()
            .map(|(line, pin, _)| (line, pin))
            .collect();
        let want = [
            (1, "v0.1.0-rc.6"),
            (1, "0.1.0"),
            (2, "v0.2.0"),
            (3, "0.1.0-rc.2"),
        ];
        assert_eq!(got, want.map(|(l, p)| (l, p.to_string())));
    }
}
