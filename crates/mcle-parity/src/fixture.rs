//! The recording format: one JSON line of header, then one per call.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;

pub const VERSION: u32 = 1;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Header {
    pub mcle_parity: u32,
    pub cloud: String,
    /// RFC 3339; the clock of a replay.
    pub recorded: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Allow {
    /// `status`, `error`, or `response.<member>…`; `[*]` stands for any index.
    pub path: String,
    pub why: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Entry {
    pub service: String,
    pub op: String,
    /// Milliseconds after the start of the recording.
    pub at: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    /// Host labels that are not members, such as a vault's name.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub host: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_version: Option<String>,
    /// Headers that change behaviour and are not members.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    pub request: Value,
    pub status: u16,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub response: Value,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub allow: Vec<Allow>,
}

#[derive(Clone, Debug)]
pub struct Fixture {
    pub header: Header,
    pub entries: Vec<Entry>,
}

impl Fixture {
    pub fn empty_object() -> Value {
        Value::Object(Map::new())
    }

    pub fn parse(text: &str) -> Result<Self, String> {
        let mut lines = text
            .lines()
            .enumerate()
            .filter(|(_, l)| !l.trim().is_empty());
        let (_, first) = lines.next().ok_or("the file is empty")?;
        let header: Header =
            serde_json::from_str(first).map_err(|e| format!("line 1: bad header: {e}"))?;
        if header.mcle_parity != VERSION {
            return Err(format!("format {} is not supported", header.mcle_parity));
        }
        let entries = lines
            .map(|(n, l)| serde_json::from_str(l).map_err(|e| format!("line {}: {e}", n + 1)))
            .collect::<Result<_, _>>()?;
        Ok(Self { header, entries })
    }

    pub fn render(&self) -> String {
        let line = |v: Result<String, serde_json::Error>| v.unwrap_or_default() + "\n";
        let mut out = line(serde_json::to_string(&self.header));
        for e in &self.entries {
            out.push_str(&line(serde_json::to_string(e)));
        }
        out
    }

    /// Scans, then writes the file readable by its owner only. Nothing is written if the scan
    /// finds anything.
    pub fn write(&self, path: &Path, tainted: &crate::scan::Taint) -> Result<(), String> {
        crate::scan::check(self, tainted)?;
        write_private(path, &self.render()).map_err(|e| format!("writing {}: {e}", path.display()))
    }
}

fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(format!(".{}.tmp", std::process::id()));
    let temporary = std::path::PathBuf::from(temporary);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut f = options.open(&temporary)?;
    let done = f
        .write_all(text.as_bytes())
        .and_then(|()| std::fs::rename(&temporary, path));
    if done.is_err() {
        std::fs::remove_file(&temporary).ok();
    }
    done
}
