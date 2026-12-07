//! Azure Container Registry's `/acr/v1` API: repository, tag and manifest properties over the
//! same repositories as the distribution API.

use crate::{error, json_reply, paginate, Reply};
use http::{Method, StatusCode};
use mcle_engine_registry::{Image, RegistryEngine, RegistryError};
use mcle_sdk::SandboxId;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

fn time(t: OffsetDateTime) -> String {
    t.format(&Rfc3339).unwrap_or_default()
}

fn attributes(e: &RegistryEngine, sb: &SandboxId, repo: &str, key: &str) -> Value {
    let mut a = json!({
        "deleteEnabled": true,
        "writeEnabled": true,
        "listEnabled": true,
        "readEnabled": true,
    });
    if let (Some(o), Some(Value::Object(set))) = (a.as_object_mut(), e.meta(sb, repo, key)) {
        o.extend(set);
    }
    a
}

/// Merges the changeable attributes in a PATCH body into what `key` has.
fn patch(
    e: &RegistryEngine,
    sb: &SandboxId,
    repo: &str,
    key: &str,
    body: &[u8],
) -> Result<(), RegistryError> {
    let doc: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let mut set: Map<String, Value> = match e.meta(sb, repo, key) {
        Some(Value::Object(m)) => m,
        _ => Map::new(),
    };
    for k in [
        "deleteEnabled",
        "writeEnabled",
        "listEnabled",
        "readEnabled",
    ] {
        if let Some(v) = doc.get(k).filter(|v| v.is_boolean()) {
            set.insert(k.into(), v.clone());
        }
    }
    e.set_meta(sb, repo, key, Value::Object(set))
}

fn tag(e: &RegistryEngine, sb: &SandboxId, repo: &str, name: &str, i: &Image) -> Value {
    json!({
        "name": name,
        "digest": i.digest,
        "createdTime": time(i.pushed),
        "lastUpdateTime": time(i.pushed),
        "signed": false,
        "changeableAttributes": attributes(e, sb, repo, &format!("tag:{name}")),
    })
}

fn manifest(e: &RegistryEngine, sb: &SandboxId, repo: &str, i: &Image) -> Value {
    let mut m = json!({
        "digest": i.digest,
        "imageSize": i.size,
        "createdTime": time(i.pushed),
        "lastUpdateTime": time(i.pushed),
        "mediaType": i.media_type,
        "tags": i.tags,
        "changeableAttributes": attributes(e, sb, repo, &format!("manifest:{}", i.digest)),
    });
    if let Some(a) = &i.artifact_type {
        m["configMediaType"] = json!(a);
    }
    m
}

fn list<T>(
    items: Vec<T>,
    q: &HashMap<String, String>,
    key: impl Fn(&T) -> String,
) -> (Vec<T>, Option<usize>) {
    let n = q.get("n").and_then(|n| n.parse().ok());
    let last = q.get("last");
    let mut out: Vec<T> = items
        .into_iter()
        .filter(|i| last.is_none_or(|l| key(i) > *l))
        .collect();
    out.truncate(n.unwrap_or(usize::MAX));
    (out, n)
}

pub(crate) fn handle(
    e: &RegistryEngine,
    sb: &SandboxId,
    method: &Method,
    rest: &str,
    q: &HashMap<String, String>,
    body: &[u8],
    registry: &str,
) -> Reply {
    let r = route(e, sb, method, rest, q, body, registry);
    r.unwrap_or_else(|err| error(&err))
}

fn route(
    e: &RegistryEngine,
    sb: &SandboxId,
    method: &Method,
    rest: &str,
    q: &HashMap<String, String>,
    body: &[u8],
    registry: &str,
) -> Result<Reply, RegistryError> {
    if rest == "_catalog" {
        let (repos, n) = list(e.repositories(sb, None, None), q, Clone::clone);
        let link = paginate("/acr/v1/_catalog", &repos, n);
        return Ok(json_reply(
            StatusCode::OK,
            &json!({"repositories": repos}),
            &link,
        ));
    }
    if let Some((name, digest)) = rest.rsplit_once("/_manifests/") {
        let images = e.images(sb, name)?;
        let i = images
            .iter()
            .find(|i| i.digest == digest)
            .ok_or(RegistryError::ManifestUnknown)?;
        if method == Method::PATCH {
            patch(e, sb, name, &format!("manifest:{digest}"), body)?;
        } else if method != Method::GET {
            return Ok(crate::unsupported());
        }
        let doc =
            json!({"registry": registry, "imageName": name, "manifest": manifest(e, sb, name, i)});
        return Ok(json_reply(StatusCode::OK, &doc, &[]));
    }
    if let Some(name) = rest.strip_suffix("/_manifests") {
        let mut images = e.images(sb, name)?;
        if q.get("orderby").map(String::as_str) == Some("timeasc") {
            images.reverse();
        }
        let (images, n) = list(images, q, |i| i.digest.clone());
        let ms: Vec<Value> = images.iter().map(|i| manifest(e, sb, name, i)).collect();
        let link = paginate(
            &format!("/acr/v1/{name}/_manifests"),
            &images.iter().map(|i| i.digest.clone()).collect::<Vec<_>>(),
            n,
        );
        let doc = json!({"registry": registry, "imageName": name, "manifests": ms});
        return Ok(json_reply(StatusCode::OK, &doc, &link));
    }
    if let Some((name, t)) = rest.rsplit_once("/_tags/") {
        let images = e.images(sb, name)?;
        let i = images
            .iter()
            .find(|i| i.tags.iter().any(|x| x == t))
            .ok_or(RegistryError::ManifestUnknown)?;
        match *method {
            Method::DELETE => {
                e.delete_manifest(sb, name, t)?;
                return Ok(crate::reply(StatusCode::ACCEPTED, Default::default(), &[]));
            }
            Method::PATCH => patch(e, sb, name, &format!("tag:{t}"), body)?,
            Method::GET => {}
            _ => return Ok(crate::unsupported()),
        }
        let doc = json!({"registry": registry, "imageName": name, "tag": tag(e, sb, name, t, i)});
        return Ok(json_reply(StatusCode::OK, &doc, &[]));
    }
    if let Some(name) = rest.strip_suffix("/_tags") {
        let images = e.images(sb, name)?;
        let mut tags: Vec<(String, &Image)> = images
            .iter()
            .flat_map(|i| i.tags.iter().map(move |t| (t.clone(), i)))
            .filter(|(_, i)| q.get("digest").is_none_or(|d| &i.digest == d))
            .collect();
        match q.get("orderby").map(String::as_str) {
            Some("timedesc") => {
                tags.sort_by(|a, b| b.1.pushed.cmp(&a.1.pushed).then(a.0.cmp(&b.0)))
            }
            Some("timeasc") => tags.sort_by(|a, b| a.1.pushed.cmp(&b.1.pushed).then(a.0.cmp(&b.0))),
            _ => tags.sort_by(|a, b| a.0.cmp(&b.0)),
        }
        let (tags, n) = list(tags, q, |(t, _)| t.clone());
        let names: Vec<String> = tags.iter().map(|(t, _)| t.clone()).collect();
        let link = paginate(&format!("/acr/v1/{name}/_tags"), &names, n);
        let out: Vec<Value> = tags.iter().map(|(t, i)| tag(e, sb, name, t, i)).collect();
        let doc = json!({"registry": registry, "imageName": name, "tags": out});
        return Ok(json_reply(StatusCode::OK, &doc, &link));
    }
    let name = rest;
    if !e.repository_exists(sb, name) {
        return Err(RegistryError::NameUnknown);
    }
    match *method {
        Method::DELETE => {
            let images = e.images(sb, name)?;
            e.delete_repository(sb, name);
            let doc = json!({
                "manifestsDeleted": images.iter().map(|i| i.digest.clone()).collect::<Vec<_>>(),
                "tagsDeleted": images.iter().flat_map(|i| i.tags.clone()).collect::<Vec<_>>(),
            });
            return Ok(json_reply(StatusCode::ACCEPTED, &doc, &[]));
        }
        Method::PATCH => patch(e, sb, name, "", body)?,
        Method::GET => {}
        _ => return Ok(crate::unsupported()),
    }
    let images = e.images(sb, name)?;
    let created = e.created(sb, name).unwrap_or(OffsetDateTime::UNIX_EPOCH);
    let updated = images.iter().map(|i| i.pushed).max().unwrap_or(created);
    let doc = json!({
        "registry": registry,
        "imageName": name,
        "createdTime": time(created),
        "lastUpdateTime": time(updated),
        "manifestCount": images.len(),
        "tagCount": images.iter().map(|i| i.tags.len()).sum::<usize>(),
        "changeableAttributes": attributes(e, sb, name, ""),
    });
    Ok(json_reply(StatusCode::OK, &doc, &[]))
}
