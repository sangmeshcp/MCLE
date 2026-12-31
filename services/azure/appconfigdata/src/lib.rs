#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_engine_config::{
    glob, split_filter, ConfigEngine, ConfigError, Item, Precondition, Put, Revision, Selector,
    Snapshot,
};
use mcle_sdk::util::{percent_decode, percent_encode};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::Arc;
use time::format_description::well_known::{Rfc2822, Rfc3339};
use time::{Duration, OffsetDateTime};

const PAGE: usize = 100;
const KV_TYPE: &str = "application/vnd.microsoft.appconfig.kv+json; charset=utf-8";
const DEFAULT_RETENTION: i64 = 2_592_000;

/// App Configuration stores, addressed by host (`<store>.azconfig.io`). Each key-value is a
/// config-engine item named by store, key and label; its history is the store's revisions.
pub struct AppConfigData {
    engine: ConfigEngine,
    host: Host,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let _ = adapter;
    Arc::new(AppConfigData {
        engine: ConfigEngine::new(host),
        host: host.clone(),
    })
}

/// The engine key of one key-value. The ARM `keyValues` resource uses the same key.
pub fn item_key(store: &str, key: &str, label: Option<&str>) -> String {
    format!(
        "{}{}|{}",
        prefix(store),
        percent_encode(key),
        percent_encode(label.unwrap_or_default())
    )
}

fn prefix(store: &str) -> String {
    format!("azure/{}|", store.to_ascii_lowercase())
}

fn snapshot_key(store: &str, name: &str) -> String {
    format!("azure/{}|{name}", store.to_ascii_lowercase())
}

/// Splits an engine key back into key and label.
fn split_key(k: &str) -> (String, Option<String>) {
    let rest = k.split_once('|').map(|(_, r)| r).unwrap_or(k);
    let (key, label) = rest.rsplit_once('|').unwrap_or((rest, ""));
    let label = percent_decode(label);
    (percent_decode(key), (!label.is_empty()).then_some(label))
}

fn rfc3339(t: OffsetDateTime) -> String {
    t.format(&Rfc3339).unwrap_or_default()
}

fn http_date(t: OffsetDateTime) -> String {
    t.format(&Rfc2822)
        .unwrap_or_default()
        .replace("+0000", "GMT")
}

/// `Accept-Datetime` as RFC 1123, RFC 3339, or Python's `str(datetime)`.
fn parse_time(s: &str) -> Option<OffsetDateTime> {
    let s = s.trim();
    OffsetDateTime::parse(&s.replace("GMT", "+0000"), &Rfc2822)
        .or_else(|_| OffsetDateTime::parse(&s.replacen(' ', "T", 1), &Rfc3339))
        .or_else(|_| OffsetDateTime::parse(&format!("{}Z", s.replacen(' ', "T", 1)), &Rfc3339))
        .ok()
}

fn unquote(s: &str) -> &str {
    s.trim().trim_start_matches("W/").trim_matches('"')
}

fn problem(status: u16, kind: &str, title: &str) -> OpOutput {
    let mut out = OpOutput::json_status(
        status,
        json!({"type": format!("https://azconfig.io/errors/{kind}"), "title": title, "status": status}),
    );
    out.headers
        .push(("Content-Type".into(), "application/problem+json".into()));
    out
}

fn engine_error(e: ConfigError) -> OpOutput {
    match e {
        ConfigError::NotFound | ConfigError::NoSuchVersion => {
            problem(404, "not-found", "The resource was not found")
        }
        ConfigError::PreconditionFailed => {
            problem(412, "precondition-failed", "Precondition failed")
        }
        ConfigError::Locked => problem(
            409,
            "key-locked",
            "Modifying key-value with read-only in not allowed",
        ),
        ConfigError::Exists => problem(409, "already-exists", "The resource already exists"),
        ConfigError::HistoryFull | ConfigError::Store(_) => {
            problem(500, "internal", "The server failed to store the change")
        }
    }
}

fn bad(name: &str, detail: &str) -> OpOutput {
    let mut out = problem(400, "invalid-argument", "Invalid request parameter");
    if let mcle_sdk::Body::Json(v) = &mut out.body {
        v["name"] = json!(name);
        v["detail"] = json!(detail);
    }
    out
}

fn kv_json(key: &str, label: Option<&str>, rev: &Revision, locked: bool) -> Value {
    json!({
        "etag": rev.etag,
        "key": key,
        "label": label,
        "content_type": rev.content_type,
        "value": rev.value,
        "tags": rev.tags,
        "locked": locked,
        "last_modified": rfc3339(rev.modified),
    })
}

fn select(mut v: Value, fields: Option<&str>) -> Value {
    let Some(fields) = fields.filter(|f| !f.is_empty()) else {
        return v;
    };
    let keep: Vec<String> = fields
        .split(',')
        .map(|f| f.trim().to_ascii_lowercase())
        .collect();
    if let Some(m) = v.as_object_mut() {
        m.retain(|k, _| keep.iter().any(|f| f == k));
    }
    v
}

/// One key or label filter: comma-separated patterns, `*` wildcards, `\0` for no label.
struct Filter(Option<Vec<String>>);

impl Filter {
    fn new(f: Option<&str>) -> Self {
        Filter(f.filter(|f| !f.is_empty() && *f != "*").map(split_filter))
    }
    fn matches(&self, v: Option<&str>) -> bool {
        match &self.0 {
            None => true,
            Some(pats) => pats.iter().any(|p| match v {
                None => p == "\0",
                Some(v) => p != "\0" && glob(p, v),
            }),
        }
    }
}

fn tags_match(tags: &BTreeMap<String, String>, wanted: &[String]) -> bool {
    wanted.iter().all(|t| {
        let (k, v) = t.split_once('=').unwrap_or((t, ""));
        match v {
            "\0" => !tags.contains_key(k),
            _ => tags.get(k).is_some_and(|x| x == v),
        }
    })
}

/// A short tag for a page of results, so clients can ask whether the page changed.
fn page_etag<'a>(etags: impl Iterator<Item = &'a str>) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for e in etags {
        for b in e.bytes().chain(*b"|") {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    }
    format!("{h:016x}")
}

struct Req<'a> {
    input: &'a OpInput,
    store: String,
    base: String,
}

impl Req<'_> {
    fn q(&self, name: &str) -> Option<&str> {
        self.input
            .query
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
    fn all(&self, name: &str) -> Vec<String> {
        self.input
            .query
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.clone())
            .collect()
    }
    fn h(&self, name: &str) -> Option<&str> {
        self.input.header(name)
    }
    fn label(&self) -> Option<String> {
        self.q("label")
            .filter(|l| !l.is_empty() && *l != "\0")
            .map(str::to_string)
    }
    fn pre(&self) -> Precondition<'_> {
        if let Some(m) = self.h("if-match") {
            Precondition::IfMatch(unquote(m))
        } else if let Some(m) = self.h("if-none-match") {
            Precondition::IfNoneMatch(unquote(m))
        } else {
            Precondition::Any
        }
    }
    fn at(&self) -> Result<Option<OffsetDateTime>, OpOutput> {
        match self.h("accept-datetime") {
            None => Ok(None),
            Some(s) => parse_time(s)
                .map(Some)
                .ok_or_else(|| bad("Accept-Datetime", "Invalid date format")),
        }
    }
    fn after(&self) -> usize {
        self.q("After").and_then(|a| a.parse().ok()).unwrap_or(0)
    }
}

impl AppConfigData {
    fn now(&self) -> OffsetDateTime {
        self.host.clock.now()
    }

    fn single(&self, key: &str, label: Option<&str>, rev: &Revision, locked: bool) -> OpOutput {
        let mut out = OpOutput::json(kv_json(key, label, rev, locked));
        out.headers.extend([
            ("ETag".to_string(), format!("\"{}\"", rev.etag)),
            ("Last-Modified".to_string(), http_date(rev.modified)),
            ("Content-Type".to_string(), KV_TYPE.to_string()),
        ]);
        out
    }

    /// One page of `items` with paging links; 304 when the client's page ETag still holds.
    fn page(&self, r: &Req, path: &str, items: Vec<Value>, head: bool, media: &str) -> OpOutput {
        let start = r.after().min(items.len());
        let end = (start + PAGE).min(items.len());
        let chunk: Vec<Value> = items[start..end].to_vec();
        let etag = page_etag(chunk.iter().map(|v| v["etag"].as_str().unwrap_or("")));
        let next = (end < items.len()).then(|| {
            let mut q: Vec<String> = r
                .input
                .query
                .iter()
                .filter(|(k, _)| !k.eq_ignore_ascii_case("After"))
                .map(|(k, v)| format!("{}={}", percent_encode(k), percent_encode(v)))
                .collect();
            q.push(format!("After={end}"));
            format!("{path}?{}", q.join("&"))
        });
        let unchanged = r.h("if-none-match").is_some_and(|m| unquote(m) == etag);
        let mut out = if unchanged {
            OpOutput::empty(304)
        } else if head {
            OpOutput::empty(200)
        } else {
            let mut body = json!({"items": chunk});
            if let Some(n) = &next {
                body["@nextLink"] = json!(n);
            }
            OpOutput::json(body)
        };
        out.headers.push(("ETag".into(), format!("\"{etag}\"")));
        out.headers.push((
            "Content-Type".into(),
            format!("application/vnd.microsoft.appconfig.{media}+json; charset=utf-8"),
        ));
        if let Some(n) = next {
            out.headers
                .push(("Link".into(), format!("<{n}>; rel=\"next\"")));
        }
        out
    }

    fn items(&self, ctx: &RequestContext, store: &str) -> Vec<(String, Option<String>, Item)> {
        self.engine
            .list_all(&ctx.sandbox, &prefix(store))
            .into_iter()
            .filter(|(k, _)| k.matches('|').count() == 2)
            .map(|(k, i)| {
                let (key, label) = split_key(&k);
                (key, label, i)
            })
            .collect()
    }

    /// Key-values current at `at` (now when absent) that pass the key, label and tag filters.
    fn matching(
        &self,
        ctx: &RequestContext,
        store: &str,
        keys: &Filter,
        labels: &Filter,
        tags: &[String],
        at: Option<OffsetDateTime>,
    ) -> Vec<(String, Option<String>, Revision, bool)> {
        let mut out: Vec<_> = self
            .items(ctx, store)
            .into_iter()
            .filter(|(k, l, _)| keys.matches(Some(k)) && labels.matches(l.as_deref()))
            .filter_map(|(k, l, item)| {
                let rev = match at {
                    Some(t) => item.find(Selector::At(t)).cloned(),
                    None => item.current().cloned(),
                }?;
                let locked = at.is_none() && item.locked;
                tags_match(&rev.tags, tags).then_some((k, l, rev, locked))
            })
            .collect();
        out.sort_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
        out
    }

    fn snapshot_json(&self, name: &str, s: &Snapshot) -> Value {
        let m = &s.meta;
        let size: usize = s
            .items
            .iter()
            .map(|(_, r)| r.value.len() + r.etag.len() + 64)
            .sum();
        json!({
            "name": name,
            "status": m["status"],
            "filters": m["filters"],
            "composition_type": m["composition_type"],
            "created": rfc3339(s.created),
            "expires": m["expires"],
            "retention_period": m["retention_period"],
            "size": size,
            "items_count": s.items.len(),
            "tags": m["tags"],
            "etag": s.etag,
        })
    }

    fn snapshot_out(&self, name: &str, s: &Snapshot, status: u16) -> OpOutput {
        let mut out = OpOutput::json_status(status, self.snapshot_json(name, s));
        out.headers.extend([
            ("ETag".to_string(), format!("\"{}\"", s.etag)),
            (
                "Content-Type".to_string(),
                "application/vnd.microsoft.appconfig.snapshot+json; charset=utf-8".to_string(),
            ),
        ]);
        out
    }

    fn create_snapshot(
        &self,
        ctx: &RequestContext,
        r: &Req,
        name: &str,
    ) -> Result<OpOutput, OpOutput> {
        let b = &r.input.body;
        let filters = b["filters"].as_array().cloned().unwrap_or_default();
        if filters.is_empty() || filters.len() > 3 {
            return Err(bad("filters", "Between 1 and 3 filters are required"));
        }
        let composition = b["composition_type"].as_str().unwrap_or("key");
        if !matches!(composition, "key" | "key_label") {
            return Err(bad("composition_type", "Must be 'key' or 'key_label'"));
        }
        let retention = b["retention_period"].as_i64().unwrap_or(DEFAULT_RETENTION);
        if !(3600..=7_776_000).contains(&retention) {
            return Err(bad(
                "retention_period",
                "Must be between 3600 and 7776000 seconds",
            ));
        }
        let mut chosen: BTreeMap<(String, Option<String>), (String, Revision)> = BTreeMap::new();
        for f in &filters {
            let Some(key) = f["key"].as_str() else {
                return Err(bad("filters", "Each filter needs a key"));
            };
            let tags: Vec<String> = f["tags"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|t| t.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            let label = f["label"].as_str().unwrap_or("\0");
            for (k, l, rev, _) in self.matching(
                ctx,
                &r.store,
                &Filter::new(Some(key)),
                &Filter::new(Some(if label.is_empty() { "\0" } else { label })),
                &tags,
                None,
            ) {
                let slot = if composition == "key" {
                    (k.clone(), None)
                } else {
                    (k.clone(), l.clone())
                };
                chosen.insert(slot, (item_key(&r.store, &k, l.as_deref()), rev));
            }
        }
        let meta = json!({
            "status": "ready",
            "filters": filters,
            "composition_type": composition,
            "retention_period": retention,
            "tags": b["tags"].as_object().cloned().unwrap_or_default(),
            "expires": Value::Null,
        });
        let snap = self
            .engine
            .create_snapshot(
                &ctx.sandbox,
                &snapshot_key(&r.store, name),
                chosen.into_values().collect(),
                meta,
            )
            .map_err(engine_error)?;
        let mut out = self.snapshot_out(name, &snap, 201);
        out.headers.push((
            "Operation-Location".into(),
            format!(
                "{}/operations?snapshot={}&api-version={}",
                r.base,
                percent_encode(name),
                r.q("api-version").unwrap_or("2024-09-01")
            ),
        ));
        Ok(out)
    }

    fn handle(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, OpOutput> {
        let host = input
            .header("host")
            .unwrap_or("store.azconfig.io")
            .to_string();
        let store = host
            .split(['.', ':'])
            .next()
            .unwrap_or_default()
            .to_string();
        let r = Req {
            input,
            store,
            base: format!("https://{host}"),
        };
        let sb = &ctx.sandbox;
        let head = op.starts_with("Check");
        let select_fields = r.q("$Select");
        match op {
            "GetKeyValues" | "CheckKeyValues" => {
                let items: Vec<Value> = if let Some(snap) = r.q("snapshot") {
                    let s = self
                        .engine
                        .snapshot(sb, &snapshot_key(&r.store, snap))
                        .ok_or_else(|| problem(404, "not-found", "Snapshot not found"))?;
                    if s.meta["status"] == "archived" && self.expired(&s) {
                        return Err(problem(404, "not-found", "Snapshot not found"));
                    }
                    s.items
                        .iter()
                        .map(|(k, rev)| {
                            let (key, label) = split_key(k);
                            select(kv_json(&key, label.as_deref(), rev, false), select_fields)
                        })
                        .collect()
                } else {
                    self.matching(
                        ctx,
                        &r.store,
                        &Filter::new(r.q("key")),
                        &Filter::new(r.q("label")),
                        &r.all("tags"),
                        r.at()?,
                    )
                    .into_iter()
                    .map(|(k, l, rev, locked)| {
                        select(kv_json(&k, l.as_deref(), &rev, locked), select_fields)
                    })
                    .collect()
                };
                Ok(self.page(&r, "/kv", items, head, "kvset"))
            }
            "GetKeys" | "CheckKeys" => {
                let names = Filter::new(r.q("name"));
                let at = r.at()?;
                let mut keys: Vec<String> = self
                    .items(ctx, &r.store)
                    .into_iter()
                    .filter(|(k, _, i)| {
                        names.matches(Some(k))
                            && match at {
                                Some(t) => i.find(Selector::At(t)).is_some(),
                                None => i.live(),
                            }
                    })
                    .map(|(k, _, _)| k)
                    .collect();
                keys.dedup();
                let items = keys.into_iter().map(|k| json!({"name": k})).collect();
                Ok(self.page(&r, "/keys", items, head, "keyset"))
            }
            "GetLabels" | "CheckLabels" => {
                let names = Filter::new(r.q("name"));
                let at = r.at()?;
                let mut labels: Vec<Option<String>> = self
                    .items(ctx, &r.store)
                    .into_iter()
                    .filter(|(_, l, i)| {
                        names.matches(l.as_deref())
                            && match at {
                                Some(t) => i.find(Selector::At(t)).is_some(),
                                None => i.live(),
                            }
                    })
                    .map(|(_, l, _)| l)
                    .collect();
                labels.sort();
                labels.dedup();
                let items = labels
                    .into_iter()
                    .map(|l| select(json!({"name": l}), select_fields))
                    .collect();
                Ok(self.page(&r, "/labels", items, head, "labelset"))
            }
            "GetRevisions" | "CheckRevisions" => {
                let keys = Filter::new(r.q("key"));
                let labels = Filter::new(r.q("label"));
                let tags = r.all("tags");
                let at = r.at()?;
                let mut revs: Vec<(String, Option<String>, Revision, bool)> = self
                    .items(ctx, &r.store)
                    .into_iter()
                    .filter(|(k, l, _)| keys.matches(Some(k)) && labels.matches(l.as_deref()))
                    .flat_map(|(k, l, item)| {
                        let locked = item.locked && item.live();
                        let last = item.revisions.last().map(|r| r.version);
                        item.revisions
                            .into_iter()
                            .map(move |rev| {
                                let lk = locked && Some(rev.version) == last;
                                (k.clone(), l.clone(), rev, lk)
                            })
                            .collect::<Vec<_>>()
                    })
                    .filter(|(_, _, rev, _)| {
                        tags_match(&rev.tags, &tags) && at.is_none_or(|t| rev.modified <= t)
                    })
                    .collect();
                revs.sort_by(|a, b| {
                    b.2.modified
                        .cmp(&a.2.modified)
                        .then(b.2.version.cmp(&a.2.version))
                });
                let items = revs
                    .into_iter()
                    .map(|(k, l, rev, locked)| {
                        select(kv_json(&k, l.as_deref(), &rev, locked), select_fields)
                    })
                    .collect();
                Ok(self.page(&r, "/revisions", items, head, "kvset"))
            }
            "GetKeyValue" | "CheckKeyValue" => {
                let key = input.param("key").unwrap_or_default().to_string();
                let label = r.label();
                let item = self
                    .engine
                    .get(sb, &item_key(&r.store, &key, label.as_deref()))
                    .ok_or_else(|| engine_error(ConfigError::NotFound))?;
                let at = r.at()?;
                let rev = match at {
                    Some(t) => item.find(Selector::At(t)),
                    None => item.current(),
                }
                .cloned()
                .ok_or_else(|| engine_error(ConfigError::NotFound))?;
                let locked = at.is_none() && item.locked;
                if let Some(m) = r.h("if-match") {
                    if m.trim() != "*" && unquote(m) != rev.etag {
                        return Err(engine_error(ConfigError::PreconditionFailed));
                    }
                }
                if let Some(m) = r.h("if-none-match") {
                    if m.trim() == "*" || unquote(m) == rev.etag {
                        let mut out = OpOutput::empty(304);
                        out.headers
                            .push(("ETag".into(), format!("\"{}\"", rev.etag)));
                        return Ok(out);
                    }
                }
                let mut out = self.single(&key, label.as_deref(), &rev, locked);
                out.body = mcle_sdk::Body::Json(select(
                    kv_json(&key, label.as_deref(), &rev, locked),
                    select_fields,
                ));
                if head {
                    out.body = mcle_sdk::Body::Empty;
                }
                Ok(out)
            }
            "PutKeyValue" => {
                let key = input.param("key").unwrap_or_default().to_string();
                if key.is_empty() || key == "." || key == ".." || key.contains('%') {
                    return Err(bad("key", "Invalid key name"));
                }
                let label = r.label();
                let b = &input.body;
                let tags: BTreeMap<String, String> = b["tags"]
                    .as_object()
                    .map(|m| {
                        m.iter()
                            .map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_string()))
                            .collect()
                    })
                    .unwrap_or_default();
                let put = Put {
                    value: b["value"].as_str().unwrap_or_default().to_string(),
                    content_type: b["content_type"].as_str().map(str::to_string),
                    tags,
                    meta: Value::Null,
                };
                let rev = self
                    .engine
                    .put(
                        sb,
                        &item_key(&r.store, &key, label.as_deref()),
                        put,
                        r.pre(),
                        None,
                    )
                    .map_err(engine_error)?;
                Ok(self.single(&key, label.as_deref(), &rev, false))
            }
            "DeleteKeyValue" => {
                let key = input.param("key").unwrap_or_default().to_string();
                let label = r.label();
                let ek = item_key(&r.store, &key, label.as_deref());
                match self.engine.delete(sb, &ek, r.pre()) {
                    Ok(rev) => Ok(self.single(&key, label.as_deref(), &rev, false)),
                    Err(ConfigError::NotFound) if r.h("if-match").is_none() => {
                        Ok(OpOutput::empty(204))
                    }
                    Err(ConfigError::NotFound) => {
                        Err(engine_error(ConfigError::PreconditionFailed))
                    }
                    Err(e) => Err(engine_error(e)),
                }
            }
            "PutLock" | "DeleteLock" => {
                let key = input.param("key").unwrap_or_default().to_string();
                let label = r.label();
                let rev = self
                    .engine
                    .set_locked(
                        sb,
                        &item_key(&r.store, &key, label.as_deref()),
                        op == "PutLock",
                        r.pre(),
                    )
                    .map_err(engine_error)?;
                Ok(self.single(&key, label.as_deref(), &rev, op == "PutLock"))
            }
            "GetSnapshots" | "CheckSnapshots" => {
                let names = Filter::new(r.q("name"));
                let statuses: Vec<String> = r
                    .q("status")
                    .map(|s| s.split(',').map(|x| x.trim().to_string()).collect())
                    .unwrap_or_default();
                let items = self
                    .engine
                    .snapshots(sb, &prefix(&r.store))
                    .into_iter()
                    .filter_map(|(k, s)| {
                        let name = k.split_once('|').map(|(_, n)| n.to_string())?;
                        let v = self.snapshot_json(&name, &self.refresh(&s));
                        let ok = names.matches(Some(&name))
                            && (statuses.is_empty()
                                || statuses.iter().any(|st| v["status"] == st.as_str()));
                        ok.then(|| select(v, select_fields))
                    })
                    .collect();
                Ok(self.page(&r, "/snapshots", items, head, "snapshotset"))
            }
            "GetSnapshot" | "CheckSnapshot" => {
                let name = input.param("name").unwrap_or_default().to_string();
                let s = self
                    .engine
                    .snapshot(sb, &snapshot_key(&r.store, &name))
                    .map(|s| self.refresh(&s))
                    .ok_or_else(|| problem(404, "not-found", "Snapshot not found"))?;
                if let Some(m) = r.h("if-match") {
                    if m.trim() != "*" && unquote(m) != s.etag {
                        return Err(engine_error(ConfigError::PreconditionFailed));
                    }
                }
                if let Some(m) = r.h("if-none-match") {
                    if unquote(m) == s.etag {
                        return Ok(OpOutput::empty(304));
                    }
                }
                let mut out = self.snapshot_out(&name, &s, 200);
                out.body =
                    mcle_sdk::Body::Json(select(self.snapshot_json(&name, &s), select_fields));
                if head {
                    out.body = mcle_sdk::Body::Empty;
                }
                Ok(out)
            }
            "CreateSnapshot" => {
                let name = input.param("name").unwrap_or_default().to_string();
                if name.is_empty() || name.len() > 256 || name.contains('|') {
                    return Err(bad("name", "Invalid snapshot name"));
                }
                self.create_snapshot(ctx, &r, &name)
            }
            "UpdateSnapshot" => {
                let name = input.param("name").unwrap_or_default().to_string();
                let sk = snapshot_key(&r.store, &name);
                let cur = self
                    .engine
                    .snapshot(sb, &sk)
                    .ok_or_else(|| problem(404, "not-found", "Snapshot not found"))?;
                if let Some(m) = r.h("if-match") {
                    if unquote(m) != cur.etag {
                        return Err(engine_error(ConfigError::PreconditionFailed));
                    }
                }
                let status = input.body["status"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                if !matches!(status.as_str(), "ready" | "archived") {
                    return Err(bad("status", "Must be 'ready' or 'archived'"));
                }
                let now = self.now();
                let s = self
                    .engine
                    .update_snapshot(sb, &sk, |m| {
                        let retention = m["retention_period"].as_i64().unwrap_or(DEFAULT_RETENTION);
                        m["expires"] = if status == "archived" {
                            json!(rfc3339(now + Duration::seconds(retention)))
                        } else {
                            Value::Null
                        };
                        m["status"] = json!(status);
                    })
                    .map_err(engine_error)?;
                Ok(self.snapshot_out(&name, &s, 200))
            }
            "GetOperationDetails" => {
                let name = r.q("snapshot").unwrap_or_default();
                if self
                    .engine
                    .snapshot(sb, &snapshot_key(&r.store, name))
                    .is_none()
                {
                    return Err(problem(404, "not-found", "Operation not found"));
                }
                Ok(OpOutput::json(json!({"id": name, "status": "Succeeded"})))
            }
            _ => Err(problem(501, "not-implemented", op)),
        }
    }

    fn expired(&self, s: &Snapshot) -> bool {
        s.meta["expires"]
            .as_str()
            .and_then(|e| OffsetDateTime::parse(e, &Rfc3339).ok())
            .is_some_and(|e| e <= self.now())
    }

    /// An archived snapshot past its retention reads as expired.
    fn refresh(&self, s: &Snapshot) -> Snapshot {
        let mut s = s.clone();
        if s.meta["status"] == "archived" && self.expired(&s) {
            s.meta["status"] = json!("expired");
        }
        s
    }
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for AppConfigData {
    fn manifest(&self) -> &'static ServiceManifest {
        &gen::MANIFEST
    }
    fn routes(&self) -> &'static RouteTable {
        &gen::ROUTES
    }
    fn ops(&self) -> &'static [OpMeta] {
        &gen::OPS
    }

    async fn dispatch(
        &self,
        ctx: &RequestContext,
        op: OpId,
        input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let _turn = TURN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        Ok(self.handle(ctx, meta.name, &input).unwrap_or_else(|e| e))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_round_trip_and_filters() {
        let k = item_key("S1", "a|b/c", Some("prod"));
        assert_eq!(split_key(&k), ("a|b/c".into(), Some("prod".into())));
        assert_eq!(split_key(&item_key("s1", "x", None)), ("x".into(), None));
        let f = Filter::new(Some("app*,other"));
        assert!(f.matches(Some("app:1")) && f.matches(Some("other")) && !f.matches(Some("x")));
        let nul = Filter::new(Some("\0"));
        assert!(nul.matches(None) && !nul.matches(Some("a")));
        assert!(parse_time("2026-01-01 00:00:00.5+00:00").is_some());
        assert!(parse_time("Thu, 01 Jan 2026 00:00:00 GMT").is_some());
    }
}
