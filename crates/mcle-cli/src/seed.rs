//! Declarative seeding (`mcle.seed.yaml` / `mcle.seed.json`) and `--init-dir` hooks.
//!
//! Seeds resources against the live emulator right after startup so every created resource
//! passes through the real service facades and produces native ARNs, IDs, and state.

use crate::client;
use anyhow::{anyhow, bail, Context, Result};
use mcle_gateway::Gateway;
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};

const AWS_AUTH_S3: &str =
    "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20260101/us-east-1/s3/aws4_request, SignedHeaders=host, Signature=mcle";
const AWS_AUTH_SM: &str =
    "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20260101/us-east-1/secretsmanager/aws4_request, SignedHeaders=host, Signature=mcle";
const AWS_AUTH_SSM: &str =
    "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20260101/us-east-1/ssm/aws4_request, SignedHeaders=host, Signature=mcle";
const AWS_AUTH_SQS: &str =
    "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20260101/us-east-1/sqs/aws4_request, SignedHeaders=host, Signature=mcle";
const AWS_AUTH_SNS: &str =
    "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20260101/us-east-1/sns/aws4_request, SignedHeaders=host, Signature=mcle";

/// Parse a seed file (`.json`, `.yaml`, or `.yml`) into a JSON `Value`.
pub fn parse_seed_file(path: &Path) -> Result<Value> {
    let raw = std::fs::read_to_string(path)
        .with_context(|| format!("reading seed file {}", path.display()))?;
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if ext == "json" {
        return serde_json::from_str(&raw)
            .with_context(|| format!("parsing JSON seed {}", path.display()));
    }
    if raw.trim_start().starts_with('{') {
        return serde_json::from_str(&raw)
            .with_context(|| format!("parsing JSON seed {}", path.display()));
    }
    parse_yaml(&raw).with_context(|| format!("parsing YAML seed {}", path.display()))
}

/// Apply a single declarative seed file against `base_url` (e.g. `http://127.0.0.1:4700`).
pub async fn apply_seed_file(base_url: &str, path: &Path, sandbox: Option<&str>) -> Result<()> {
    let doc = parse_seed_file(path)?;
    apply_seed_value(base_url, &doc, sandbox).await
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

/// Process all entries in `--init-dir` in deterministic sorted order:
/// - `*.state.json` / `state.json`: imported into emulator state
/// - `*.seed.{yaml,yml,json}` / `mcle.seed.{yaml,yml,json}`: declarative resource seeding
/// - `*.sh`: executed via `sh` with emulator environment variables
pub async fn run_init_dir(
    gw: &Gateway,
    base_url: &str,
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
            apply_seed_file(base_url, &path, None).await?;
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

async fn expect_ok(label: &str, resp: Result<(u16, String)>) -> Result<()> {
    let (status, body) = resp?;
    if (200..300).contains(&status) {
        return Ok(());
    }
    bail!("seed {label} failed (HTTP {status}): {body}");
}

/// Sends one seed request, in `sandbox` when given whatever the document's headers say.
async fn send(
    sandbox: Option<&str>,
    method: &str,
    url: &str,
    headers: &[(String, String)],
    body: Vec<u8>,
) -> Result<(u16, String)> {
    let mut headers = headers.to_vec();
    if let Some(id) = sandbox {
        headers.retain(|(k, _)| !k.eq_ignore_ascii_case("x-mcle-sandbox"));
        headers.push(("x-mcle-sandbox".into(), id.into()));
    }
    client::request(method, url, &headers, body).await
}

pub async fn apply_seed_value(base_url: &str, doc: &Value, sandbox: Option<&str>) -> Result<()> {
    let base = base_url.trim_end_matches('/');

    // 1. AWS declarative shortcuts
    if let Some(aws) = doc.get("aws").and_then(Value::as_object) {
        if let Some(buckets) = aws.get("buckets").and_then(Value::as_array) {
            for b in buckets {
                let (name, objects) = match b {
                    Value::String(s) => (s.as_str(), None),
                    Value::Object(m) => (
                        m.get("name").and_then(Value::as_str).unwrap_or_default(),
                        m.get("objects").and_then(Value::as_array),
                    ),
                    _ => continue,
                };
                if name.is_empty() {
                    continue;
                }
                expect_ok(
                    &format!("aws bucket `{name}`"),
                    send(
                        sandbox,
                        "PUT",
                        &format!("{base}/{name}"),
                        &[("authorization".into(), AWS_AUTH_S3.into())],
                        Vec::new(),
                    )
                    .await,
                )
                .await?;
                if let Some(objs) = objects {
                    for o in objs {
                        let key = o.get("key").and_then(Value::as_str).unwrap_or_default();
                        let body = o.get("body").and_then(Value::as_str).unwrap_or_default();
                        if key.is_empty() {
                            continue;
                        }
                        expect_ok(
                            &format!("aws object `{name}/{key}`"),
                            send(
                                sandbox,
                                "PUT",
                                &format!("{base}/{name}/{}", encode_s3_key(key)),
                                &[
                                    ("authorization".into(), AWS_AUTH_S3.into()),
                                    ("content-type".into(), "application/octet-stream".into()),
                                ],
                                body.as_bytes().to_vec(),
                            )
                            .await,
                        )
                        .await?;
                    }
                }
            }
        }

        if let Some(secrets) = aws.get("secrets").and_then(Value::as_array) {
            for s in secrets {
                let Some(name) = s.get("name").and_then(Value::as_str) else {
                    continue;
                };
                let value = s.get("value").and_then(Value::as_str).unwrap_or_default();
                let payload = json!({ "Name": name, "SecretString": value }).to_string();
                expect_ok(
                    &format!("aws secret `{name}`"),
                    send(
                        sandbox,
                        "POST",
                        &format!("{base}/"),
                        &[
                            ("authorization".into(), AWS_AUTH_SM.into()),
                            ("x-amz-target".into(), "secretsmanager.CreateSecret".into()),
                            ("content-type".into(), "application/x-amz-json-1.1".into()),
                        ],
                        payload.into_bytes(),
                    )
                    .await,
                )
                .await?;
            }
        }

        if let Some(params) = aws.get("parameters").and_then(Value::as_array) {
            for p in params {
                let Some(name) = p.get("name").and_then(Value::as_str) else {
                    continue;
                };
                let value = p.get("value").and_then(Value::as_str).unwrap_or_default();
                let ty = p.get("type").and_then(Value::as_str).unwrap_or("String");
                let payload = json!({
                    "Name": name,
                    "Value": value,
                    "Type": ty,
                    "Overwrite": true
                })
                .to_string();
                expect_ok(
                    &format!("aws parameter `{name}`"),
                    send(
                        sandbox,
                        "POST",
                        &format!("{base}/"),
                        &[
                            ("authorization".into(), AWS_AUTH_SSM.into()),
                            ("x-amz-target".into(), "AmazonSSM.PutParameter".into()),
                            ("content-type".into(), "application/x-amz-json-1.1".into()),
                        ],
                        payload.into_bytes(),
                    )
                    .await,
                )
                .await?;
            }
        }

        if let Some(queues) = aws.get("queues").and_then(Value::as_array) {
            for q in queues {
                let name = match q {
                    Value::String(s) => s.as_str(),
                    Value::Object(m) => m.get("name").and_then(Value::as_str).unwrap_or_default(),
                    _ => continue,
                };
                if name.is_empty() {
                    continue;
                }
                let payload = json!({ "QueueName": name }).to_string();
                expect_ok(
                    &format!("aws queue `{name}`"),
                    send(
                        sandbox,
                        "POST",
                        &format!("{base}/"),
                        &[
                            ("authorization".into(), AWS_AUTH_SQS.into()),
                            ("x-amz-target".into(), "AmazonSQS.CreateQueue".into()),
                            ("content-type".into(), "application/x-amz-json-1.0".into()),
                        ],
                        payload.into_bytes(),
                    )
                    .await,
                )
                .await?;
            }
        }

        if let Some(topics) = aws.get("topics").and_then(Value::as_array) {
            for t in topics {
                let name = match t {
                    Value::String(s) => s.as_str(),
                    Value::Object(m) => m.get("name").and_then(Value::as_str).unwrap_or_default(),
                    _ => continue,
                };
                if name.is_empty() {
                    continue;
                }
                let form = format!("Action=CreateTopic&Name={name}&Version=2010-03-31");
                expect_ok(
                    &format!("aws topic `{name}`"),
                    send(
                        sandbox,
                        "POST",
                        &format!("{base}/"),
                        &[
                            ("authorization".into(), AWS_AUTH_SNS.into()),
                            (
                                "content-type".into(),
                                "application/x-www-form-urlencoded".into(),
                            ),
                        ],
                        form.into_bytes(),
                    )
                    .await,
                )
                .await?;
            }
        }
    }

    // Scripted model replies (RFC 0014).
    if let Some(rules) = doc.pointer("/ai/rules") {
        expect_ok(
            "ai rules",
            send(
                sandbox,
                "POST",
                &format!("{base}/_mcle/ai/rules"),
                &[],
                serde_json::to_vec(rules)?,
            )
            .await,
        )
        .await?;
    }

    // 2. Generic HTTP requests (works for any cloud, IAM, functions, topics, etc.)
    if let Some(reqs) = doc.get("requests").and_then(Value::as_array) {
        for (idx, r) in reqs.iter().enumerate() {
            let method = r.get("method").and_then(Value::as_str).unwrap_or("POST");
            let path = r.get("path").and_then(Value::as_str).unwrap_or("/");
            let mut headers = Vec::new();
            if let Some(hm) = r.get("headers").and_then(Value::as_object) {
                for (k, v) in hm {
                    if let Some(s) = v.as_str() {
                        headers.push((k.clone(), s.to_string()));
                    }
                }
            }
            let body = match r.get("body") {
                None | Some(Value::Null) => Vec::new(),
                Some(Value::String(s)) => s.as_bytes().to_vec(),
                Some(other) => serde_json::to_vec(other)?,
            };
            let url = if path.starts_with('/') {
                format!("{base}{path}")
            } else {
                format!("{base}/{path}")
            };
            expect_ok(
                &format!("request #{idx} ({method} {path})"),
                send(sandbox, method, &url, &headers, body).await,
            )
            .await?;
        }
    }

    Ok(())
}

fn encode_s3_key(key: &str) -> String {
    let mut out = String::with_capacity(key.len());
    for (i, b) in key.bytes().enumerate() {
        let is_unreserved = b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~');
        if is_unreserved || (b == b'/' && i > 0) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Minimal indentation-based YAML -> serde_json::Value parser (zero extra deps)
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct Line<'a> {
    indent: usize,
    text: &'a str,
    raw: &'a str,
}

fn preprocess_yaml(src: &str) -> Vec<Line<'_>> {
    let mut out = Vec::new();
    for raw in src.lines() {
        let stripped = strip_comment(raw).trim_end();
        if stripped.trim().is_empty() || stripped.trim() == "---" || stripped.trim() == "..." {
            continue;
        }
        let indent = stripped.bytes().take_while(|&b| b == b' ').count();
        out.push(Line {
            indent,
            text: &stripped[indent..],
            raw,
        });
    }
    out
}

fn strip_comment(s: &str) -> &str {
    let mut in_single = false;
    let mut in_double = false;
    let mut prev_space = true;
    for (i, c) in s.char_indices() {
        match c {
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            '#' if !in_single && !in_double && prev_space => return &s[..i],
            _ => {}
        }
        prev_space = c.is_whitespace();
    }
    s
}

pub fn parse_yaml(src: &str) -> Result<Value> {
    let lines = preprocess_yaml(src);
    if lines.is_empty() {
        return Ok(Value::Object(Map::new()));
    }
    let mut idx = 0;
    let val = parse_node(&lines, &mut idx, lines[0].indent)?;
    if idx < lines.len() {
        bail!(
            "unconsumed YAML at indent {}: `{}`",
            lines[idx].indent,
            lines[idx].text
        );
    }
    Ok(val)
}

fn is_block_scalar_header(s: &str) -> bool {
    matches!(s, "|" | "|-" | "|+" | ">" | ">-" | ">+")
}

fn parse_block_scalar(
    header: &str,
    lines: &[Line<'_>],
    idx: &mut usize,
    parent_indent: usize,
) -> Value {
    let folded = header.starts_with('>');
    let strip = header.ends_with('-');
    let mut block_indent: Option<usize> = None;
    let mut collected: Vec<&str> = Vec::new();
    while *idx < lines.len() && lines[*idx].indent > parent_indent {
        let bi = *block_indent.get_or_insert(lines[*idx].indent);
        let raw = lines[*idx].raw;
        let slice = if raw.len() >= bi {
            &raw[bi..]
        } else {
            lines[*idx].text
        };
        collected.push(slice.trim_end());
        *idx += 1;
    }
    let mut joined = if folded {
        collected.join(" ")
    } else {
        collected.join("\n")
    };
    if !strip && !joined.is_empty() {
        joined.push('\n');
    }
    Value::String(joined)
}

fn parse_node(lines: &[Line<'_>], idx: &mut usize, min_indent: usize) -> Result<Value> {
    if *idx >= lines.len() || lines[*idx].indent < min_indent {
        return Ok(Value::Null);
    }
    if lines[*idx].text == "-" || lines[*idx].text.starts_with("- ") {
        parse_seq(lines, idx, lines[*idx].indent)
    } else {
        parse_map(lines, idx, lines[*idx].indent)
    }
}

fn parse_value(
    v: &str,
    lines: &[Line<'_>],
    idx: &mut usize,
    parent_indent: usize,
) -> Result<Value> {
    if is_block_scalar_header(v) {
        return Ok(parse_block_scalar(v, lines, idx, parent_indent));
    }
    if v.is_empty() {
        if *idx < lines.len() && lines[*idx].indent > parent_indent {
            return parse_node(lines, idx, lines[*idx].indent);
        }
        return Ok(Value::Null);
    }
    Ok(parse_scalar(v))
}

fn parse_seq(lines: &[Line<'_>], idx: &mut usize, indent: usize) -> Result<Value> {
    let mut arr = Vec::new();
    while *idx < lines.len() && lines[*idx].indent == indent {
        let t = lines[*idx].text;
        let rest = if t == "-" {
            ""
        } else if let Some(r) = t.strip_prefix("- ") {
            r.trim()
        } else {
            break;
        };
        *idx += 1;
        if rest.is_empty() {
            if *idx < lines.len() && lines[*idx].indent > indent {
                arr.push(parse_node(lines, idx, lines[*idx].indent)?);
            } else {
                arr.push(Value::Null);
            }
        } else if let Some((k, v)) = split_kv(rest) {
            let mut map = Map::new();
            let item_indent = indent + 2;
            let val = parse_value(v, lines, idx, item_indent)?;
            map.insert(unquote(k), val);
            // Continuation keys at indent + 2 (aligned with first key after "- ")
            while *idx < lines.len() && lines[*idx].indent >= item_indent {
                let sub_indent = lines[*idx].indent;
                if sub_indent != item_indent {
                    break;
                }
                let line_t = lines[*idx].text;
                let Some((sk, sv)) = split_kv(line_t) else {
                    break;
                };
                *idx += 1;
                let sval = parse_value(sv, lines, idx, sub_indent)?;
                map.insert(unquote(sk), sval);
            }
            arr.push(Value::Object(map));
        } else {
            arr.push(parse_scalar(rest));
        }
    }
    Ok(Value::Array(arr))
}

fn parse_map(lines: &[Line<'_>], idx: &mut usize, indent: usize) -> Result<Value> {
    let mut map = Map::new();
    while *idx < lines.len() && lines[*idx].indent == indent {
        let t = lines[*idx].text;
        let Some((k, v)) = split_kv(t) else {
            bail!("expected `key: value`, got `{t}`");
        };
        *idx += 1;
        let val = parse_value(v, lines, idx, indent)?;
        map.insert(unquote(k), val);
    }
    Ok(Value::Object(map))
}

fn split_kv(s: &str) -> Option<(&str, &str)> {
    let mut in_single = false;
    let mut in_double = false;
    let bytes = s.as_bytes();
    for (i, c) in s.char_indices() {
        match c {
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            ':' if !in_single && !in_double => {
                let next_is_sep = i + 1 == bytes.len() || bytes[i + 1].is_ascii_whitespace();
                if next_is_sep {
                    return Some((s[..i].trim(), s[i + 1..].trim()));
                }
            }
            _ => {}
        }
    }
    None
}

fn decode_quoted(s: &str) -> Option<String> {
    if s.starts_with('"') && s.ends_with('"') && s.len() >= 2 {
        if let Ok(decoded) = serde_json::from_str::<String>(s) {
            return Some(decoded);
        }
        return Some(s[1..s.len() - 1].to_string());
    }
    if s.starts_with('\'') && s.ends_with('\'') && s.len() >= 2 {
        return Some(s[1..s.len() - 1].replace("''", "'"));
    }
    None
}

fn unquote(s: &str) -> String {
    let s = s.trim();
    decode_quoted(s).unwrap_or_else(|| s.to_string())
}

fn parse_scalar(s: &str) -> Value {
    let s = s.trim();
    if (s.starts_with('{') && s.ends_with('}')) || (s.starts_with('[') && s.ends_with(']')) {
        if let Ok(v) = serde_json::from_str::<Value>(s) {
            return v;
        }
    }
    if let Some(decoded) = decode_quoted(s) {
        return Value::String(decoded);
    }
    match s {
        "null" | "~" => Value::Null,
        "true" => Value::Bool(true),
        "false" => Value::Bool(false),
        _ => {
            if let Ok(n) = s.parse::<i64>() {
                Value::Number(n.into())
            } else if let Ok(f) = s.parse::<f64>() {
                serde_json::Number::from_f64(f)
                    .map(Value::Number)
                    .unwrap_or_else(|| Value::String(s.to_string()))
            } else {
                Value::String(s.to_string())
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn parses_declarative_seed_yaml() {
        let y = r#"
# Example mcle.seed.yaml
aws:
  buckets:
    - my-bucket
    - name: assets
      objects:
        - key: hello.txt
          body: "world"
  secrets:
    - name: db/pass
      value: "line1\nline2"
    - name: quoted
      value: 'it''s ok'
    - name: certificate
      value: |
        line-a
        line-b
  queues:
    - jobs
requests:
  - method: POST
    path: /
    headers:
      x-amz-target: "secretsmanager.CreateSecret"
    body: {"Name": "from-req", "SecretString": "ok"}
"#;
        let v = parse_yaml(y).unwrap();
        assert_eq!(v["aws"]["buckets"][0], "my-bucket");
        assert_eq!(v["aws"]["buckets"][1]["name"], "assets");
        assert_eq!(v["aws"]["buckets"][1]["objects"][0]["key"], "hello.txt");
        assert_eq!(v["aws"]["secrets"][0]["value"], "line1\nline2");
        assert_eq!(v["aws"]["secrets"][1]["value"], "it's ok");
        assert_eq!(v["aws"]["secrets"][2]["value"], "line-a\nline-b\n");
        assert_eq!(v["aws"]["queues"][0], "jobs");
        assert_eq!(v["requests"][0]["method"], "POST");
        assert_eq!(v["requests"][0]["body"]["Name"], "from-req");
    }

    #[test]
    fn rejects_unconsumed_yaml() {
        let bad = "aws:\n  queues:\n    - a\n   bad_indent: 1\n";
        assert!(parse_yaml(bad).is_err());
    }

    #[test]
    fn encodes_s3_keys_without_dropping_leading_slash_or_query_chars() {
        assert_eq!(encode_s3_key("hello.txt"), "hello.txt");
        assert_eq!(encode_s3_key("folder/a?b#c"), "folder/a%3Fb%23c");
        assert_eq!(encode_s3_key("/leading"), "%2Fleading");
    }
}
