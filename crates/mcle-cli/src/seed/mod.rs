//! Declarative seeding (`mcle.seed.yaml`, `mcle.seed.json`) and `--init-dir` hooks.
//!
//! Every resource is created through the cloud's own API, on its own host name, so it is the
//! same as one a client made.

mod aws;
mod azure;
mod files;
mod gcp;
mod ibm;
mod oci;
mod yaml;

use crate::client;
use anyhow::{anyhow, bail, Context, Result};
use files::Files;
use mcle_gateway::{Gateway, OWNER_HEADER};
use serde::de::{DeserializeOwned, Error as _};
use serde::{Deserialize, Deserializer};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Where a seed is applied.
#[derive(Clone, Copy)]
pub struct Target<'a> {
    /// Such as `http://127.0.0.1:4700`.
    pub base_url: &'a str,
    /// The gateway's owner key: seeds are not held to IAM policies.
    pub owner: &'a str,
    /// The sandbox, whatever the document's headers say.
    pub sandbox: Option<&'a str>,
}

/// A checked seed document.
#[derive(Default)]
pub struct Document {
    aws: aws::Seed,
    azure: azure::Seed,
    gcp: gcp::Seed,
    oci: oci::Seed,
    ibm: ibm::Seed,
    ai: Ai,
    requests: Vec<Request>,
    pub empty: bool,
}

/// Scripted model replies (RFC 0014).
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields, default)]
struct Ai {
    #[serde(deserialize_with = "or_empty")]
    rules: Vec<Value>,
}

/// Any HTTP request, for what the sections do not cover.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    #[serde(default = "post")]
    method: String,
    #[serde(default = "root")]
    path: String,
    #[serde(default, deserialize_with = "fields")]
    headers: BTreeMap<String, String>,
    #[serde(default)]
    body: Value,
}

fn post() -> String {
    "POST".into()
}

fn root() -> String {
    "/".into()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Object {
    key: String,
    #[serde(default, deserialize_with = "text")]
    body: String,
    file: Option<String>,
}

impl Object {
    fn data(&self, files: &Files) -> Result<Vec<u8>> {
        match &self.file {
            Some(f) => files.read(f),
            None => Ok(self.body.clone().into_bytes()),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Secret {
    name: String,
    #[serde(deserialize_with = "text")]
    value: String,
}

/// A list that may be written as an empty key.
fn or_empty<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Vec<T>, D::Error> {
    Ok(Option::deserialize(d)?.unwrap_or_default())
}

/// A list whose entries may be just a name.
fn named<'de, D: Deserializer<'de>, T: DeserializeOwned>(d: D) -> Result<Vec<T>, D::Error> {
    or_empty::<D, Value>(d)?
        .into_iter()
        .map(|v| match v {
            Value::String(name) => serde_json::from_value(json!({"name": name})),
            v => serde_json::from_value(v),
        })
        .collect::<Result<_, _>>()
        .map_err(D::Error::custom)
}

/// The text of a scalar, or the JSON of anything else.
fn text<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    Ok(plain(Value::deserialize(d)?))
}

fn plain(v: Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s,
        v => v.to_string(),
    }
}

fn fields<'de, D: Deserializer<'de>>(d: D) -> Result<BTreeMap<String, String>, D::Error> {
    let map: Option<BTreeMap<String, Value>> = Option::deserialize(d)?;
    let map = map.unwrap_or_default();
    Ok(map.into_iter().map(|(k, v)| (k, plain(v))).collect())
}

impl Document {
    /// Reads JSON or YAML, and refuses anything seeding would not act on.
    pub fn parse(source: &str) -> Result<Self> {
        let value: Value = if source.trim_start().starts_with('{') {
            serde_json::from_str(source).context("parsing JSON seed")?
        } else {
            yaml::parse(source).map_err(|e| anyhow!("parsing YAML seed: {e}"))?
        };
        let sections = match value {
            Value::Null => Default::default(),
            Value::Object(o) => o,
            _ => bail!("the seed document is not an object"),
        };
        let mut doc = Self {
            empty: sections.is_empty(),
            ..Self::default()
        };
        for (key, value) in sections {
            match key.as_str() {
                "aws" | "azure" | "gcp" | "oci" | "ibm" | "ai" | "requests" if value.is_null() => {}
                "aws" => doc.aws = section(&key, value)?,
                "azure" => doc.azure = section(&key, value)?,
                "gcp" => doc.gcp = section(&key, value)?,
                "oci" => doc.oci = section(&key, value)?,
                "ibm" => doc.ibm = section(&key, value)?,
                "ai" => doc.ai = section(&key, value)?,
                "requests" => doc.requests = section(&key, value)?,
                _ => bail!("unsupported seed key `{key}`"),
            }
        }
        Ok(doc)
    }

    /// Whether a generic request calls MCLE's own API.
    pub fn calls_management_api(&self) -> bool {
        self.requests
            .iter()
            .any(|r| r.path.trim_start_matches('/').starts_with("_mcle"))
    }

    /// Creates everything the document names. Relative paths start at `dir`; without one, the
    /// document cannot name local files.
    pub async fn apply(&self, target: Target<'_>, dir: Option<&Path>) -> Result<()> {
        let seeder = Seeder {
            target,
            files: Files(dir),
        };
        self.check_files(&seeder.files)?;
        self.aws.apply(&seeder).await?;
        self.azure.apply(&seeder).await?;
        self.gcp.apply(&seeder).await?;
        self.oci.apply(&seeder).await?;
        self.ibm.apply(&seeder).await?;
        if !self.ai.rules.is_empty() {
            seeder
                .call("ai rules".into(), "POST", "/_mcle/ai/rules".into())
                .json(&json!(self.ai.rules))
                .send()
                .await?;
        }
        for (i, r) in self.requests.iter().enumerate() {
            let path = format!("/{}", r.path.strip_prefix('/').unwrap_or(&r.path));
            let what = format!("request #{i} ({} {path})", r.method);
            let mut call = seeder.call(what, &r.method, path).judged();
            for (k, v) in &r.headers {
                call = call.header(k, v);
            }
            call.body = match &r.body {
                Value::Null => Vec::new(),
                Value::String(s) => s.as_bytes().to_vec(),
                v => serde_json::to_vec(v)?,
            };
            call.send().await?;
        }
        Ok(())
    }

    /// Finds missing or misplaced files before anything is created.
    fn check_files(&self, files: &Files) -> Result<()> {
        let all = (self.aws.sources())
            .chain(self.azure.sources())
            .chain(self.gcp.sources())
            .chain(self.oci.sources())
            .chain(self.ibm.sources());
        for source in all {
            files.code(source)?;
        }
        let objects = (self.aws.objects())
            .chain(self.azure.objects())
            .chain(self.gcp.objects())
            .chain(self.oci.objects())
            .chain(self.ibm.objects());
        for object in objects {
            object.data(files)?;
        }
        Ok(())
    }
}

fn section<T: DeserializeOwned>(key: &str, value: Value) -> Result<T> {
    serde_json::from_value(value).with_context(|| format!("seed key `{key}`"))
}

/// Applies one seed file.
pub async fn apply_file(target: Target<'_>, path: &Path) -> Result<()> {
    let source = std::fs::read_to_string(path)
        .with_context(|| format!("reading seed file {}", path.display()))?;
    let dir = path.parent().unwrap_or(Path::new(""));
    let apply = async { Document::parse(&source)?.apply(target, Some(dir)).await };
    apply.await.with_context(|| path.display().to_string())
}

pub fn is_snapshot_hook(name: &str) -> bool {
    name == "state.json" || name.ends_with(".state.json")
}

pub fn is_seed_hook(name: &str) -> bool {
    name.ends_with(".seed.yaml")
        || name.ends_with(".seed.yml")
        || name.ends_with(".seed.json")
        || name == "mcle.seed.yaml"
        || name == "mcle.seed.yml"
        || name == "mcle.seed.json"
}

/// The hooks in an init directory, in the order they run, with their lowercased names.
pub fn init_hooks(dir: &Path) -> Result<Vec<(String, PathBuf)>> {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
        .with_context(|| format!("reading --init-dir {}", dir.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_file())
        .collect();
    entries.sort();
    Ok(entries
        .into_iter()
        .map(|p| {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            (name.to_ascii_lowercase(), p)
        })
        .collect())
}

/// Processes the entries of `--init-dir` in sorted order: snapshots are imported, seeds
/// applied, and `*.sh` run with `sh` and the variables of `mcle env`.
pub async fn run_init_dir(
    gw: &Gateway,
    target: Target<'_>,
    env: &[(String, String)],
    dir: &Path,
) -> Result<()> {
    for (name, path) in init_hooks(dir)? {
        if is_snapshot_hook(&name) {
            let raw = std::fs::read_to_string(&path)?;
            let doc: Value = serde_json::from_str(&raw)
                .with_context(|| format!("parsing state snapshot {}", path.display()))?;
            gw.import_snapshot(doc)
                .map_err(|e| anyhow!("{}: {e}", path.display()))?;
        } else if is_seed_hook(&name) {
            apply_file(target, &path).await?;
        } else if name.ends_with(".sh") {
            let status = tokio::process::Command::new("sh")
                .arg(&path)
                .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
                .status()
                .await
                .with_context(|| format!("running init script {}", path.display()))?;
            if !status.success() {
                bail!(
                    "init script {} exited with code {}",
                    path.display(),
                    status.code().unwrap_or(1)
                );
            }
        }
    }
    Ok(())
}

/// Sends the requests of one document.
struct Seeder<'a> {
    target: Target<'a>,
    files: Files<'a>,
}

struct Call<'a> {
    target: Target<'a>,
    what: String,
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    as_owner: bool,
}

struct Reply {
    text: String,
}

impl Reply {
    fn json(&self) -> Value {
        serde_json::from_str(&self.text).unwrap_or(Value::Null)
    }

    /// The string at `pointer`, or an error naming what the service left out.
    fn string(&self, pointer: &str) -> Result<String> {
        let json = self.json();
        let found = json.pointer(pointer).and_then(Value::as_str);
        found
            .map(str::to_string)
            .with_context(|| format!("no `{pointer}` in {}", self.text))
    }
}

impl<'a> Seeder<'a> {
    fn call(&self, what: String, method: &str, path: String) -> Call<'a> {
        Call {
            target: self.target,
            what,
            method: method.into(),
            path,
            headers: Vec::new(),
            body: Vec::new(),
            as_owner: true,
        }
    }

    /// A variable `mcle env` prints, for the account the clients use by default.
    async fn env(&self, cloud: &str, name: &str) -> Result<String> {
        self.call(
            format!("{cloud} environment"),
            "GET",
            format!("/_mcle/env?cloud={cloud}"),
        )
        .send()
        .await?
        .string(&format!("/{name}"))
    }
}

impl Call<'_> {
    fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    /// The cloud's own host name, which selects the service.
    fn host(self, host: &str) -> Self {
        self.header("host", host)
    }

    fn json(self, body: &Value) -> Self {
        self.bytes("application/json", body.to_string().into_bytes())
    }

    fn bytes(mut self, content_type: &str, body: Vec<u8>) -> Self {
        self.body = body;
        self.header("content-type", content_type)
    }

    /// Leaves the request to IAM, as the caller its headers name.
    fn judged(mut self) -> Self {
        self.as_owner = false;
        self
    }

    async fn send(mut self) -> Result<Reply> {
        let own = |k: &str| k.eq_ignore_ascii_case("x-mcle-sandbox");
        if let Some(id) = self.target.sandbox {
            self.headers.retain(|(k, _)| !own(k));
            self.headers.push(("x-mcle-sandbox".into(), id.into()));
        }
        if self.as_owner {
            let owner = self.target.owner.to_string();
            self.headers.push((OWNER_HEADER.into(), owner));
        }
        let url = format!("{}{}", self.target.base_url, self.path);
        let (status, text) = client::request(&self.method, &url, &self.headers, self.body).await?;
        if !(200..300).contains(&status) {
            bail!("seed {} failed (HTTP {status}): {text}", self.what);
        }
        Ok(Reply { text })
    }
}

fn encode(value: &str) -> String {
    escape(value, |_| false)
}

/// An object key in a path: slashes stay, except a leading one.
fn encode_key(key: &str) -> String {
    escape(key, |i| i > 0)
}

fn escape(value: &str, keep_slash: impl Fn(usize) -> bool) -> String {
    let mut out = String::with_capacity(value.len());
    for (i, b) in value.bytes().enumerate() {
        let plain = b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~');
        if plain || (b == b'/' && keep_slash(i)) {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn rejects_what_would_be_ignored() {
        for good in [
            "",
            "aws:\n  queues:\n    - jobs\n",
            "aws:\n  queues:\ngcp: {topics: [a, {name: b}]}\n",
            r#"{"aws": {"secrets": [{"name": "n", "value": 12}]}}"#,
        ] {
            assert!(Document::parse(good).is_ok(), "{good}");
        }
        for bad in [
            "[]",
            r#"{"aws": {"tables": []}}"#,
            r#"{"aws": {"queues": [{"nam": "a"}]}}"#,
            r#"{"azure": {"queues": ["a"]}}"#,
            r#"{"heroku": {}}"#,
            r#"{"ai": {"models": []}}"#,
            r#"{"requests": [{"verb": "GET"}]}"#,
        ] {
            assert!(Document::parse(bad).is_err(), "{bad}");
        }
        let doc = Document::parse(r#"{"requests": [{"path": "/_mcle/reset"}]}"#).unwrap();
        assert!(doc.calls_management_api());
    }

    #[test]
    fn encodes_keys() {
        assert_eq!(encode_key("folder/a?b#c"), "folder/a%3Fb%23c");
        assert_eq!(encode_key("/leading"), "%2Fleading");
        assert_eq!(encode("a/b"), "a%2Fb");
    }
}
