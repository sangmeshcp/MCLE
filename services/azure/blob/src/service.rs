//! Account-level operations: listing containers, find by tags, delegation keys and batches.

use crate::kinds::{elements, tag_set};
use crate::objects::{esc, http_date, unesc, xml, Objects};
use crate::{error, header, Blob, ACCOUNT, CONTAINER, VERSION};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use mcle_engine_crud::CrudEngine;
use mcle_engine_object::{ListQuery, Versioning};
use mcle_sdk::invoke::{CallTarget, InternalCall, DEPTH_HEADER};
use mcle_sdk::{Body, CloudError, OpInput, OpOutput, RequestContext, ResourceId};
use serde_json::Value;
use time::format_description::well_known::Rfc3339;
use time::Duration;

/// Sub-requests one batch may carry.
const MAX_BATCH: usize = 256;

fn account_record(crud: &CrudEngine, ctx: &RequestContext, account: &str) -> Option<Value> {
    let suffix = format!("/storageaccounts/{}", account.to_ascii_lowercase());
    crud.list(&ctx.sandbox, ACCOUNT, "/")
        .into_iter()
        .find(|r| r.id.ends_with(&suffix))
        .map(|r| r.body)
}

fn no_account(method: &str) -> OpOutput {
    error(
        method,
        404,
        "ResourceNotFound",
        "The specified resource does not exist.",
    )
}

/// `Get Account Information`, which the service, containers and blobs all answer.
pub(crate) fn account_info(
    crud: &CrudEngine,
    ctx: &RequestContext,
    account: &str,
    input: &OpInput,
) -> OpOutput {
    let Some(body) = account_record(crud, ctx, account) else {
        return no_account(&input.method);
    };
    let mut out = OpOutput::empty(200);
    let text = |v: &Value, or: &str| v.as_str().unwrap_or(or).to_string();
    out.headers = vec![
        (
            "x-ms-sku-name".into(),
            text(&body["sku"]["name"], "Standard_LRS"),
        ),
        ("x-ms-account-kind".into(), text(&body["kind"], "StorageV2")),
        (
            "x-ms-is-hns-enabled".into(),
            (body["properties"]["isHnsEnabled"] == true).to_string(),
        ),
        ("x-ms-version".into(), VERSION.into()),
    ];
    out
}

/// One `key op 'value'` term of a tag expression.
#[derive(Debug, PartialEq)]
struct Term {
    key: String,
    op: &'static str,
    value: String,
}

/// `"owner"='me' AND @container='data' AND "n">='2'`.
fn expression(text: &str) -> Option<Vec<Term>> {
    let mut rest = text.trim();
    let mut out = Vec::new();
    loop {
        let (key, after) = if let Some(r) = rest.strip_prefix('"') {
            r.split_once('"')?
        } else {
            let end = rest.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '@'))?;
            (&rest[..end], &rest[end..])
        };
        let after = after.trim_start();
        let op = [">=", "<=", "=", ">", "<"]
            .into_iter()
            .find(|op| after.starts_with(op))?;
        let after = after[op.len()..].trim_start().strip_prefix('\'')?;
        let (value, after) = after.split_once('\'')?;
        if key.is_empty() {
            return None;
        }
        out.push(Term {
            key: key.to_string(),
            op,
            value: value.to_string(),
        });
        rest = after.trim_start();
        if rest.is_empty() {
            return Some(out);
        }
        let word = rest.get(..4)?;
        if !word.eq_ignore_ascii_case("and ") {
            return None;
        }
        rest = rest[4..].trim_start();
    }
}

impl Term {
    fn holds(&self, actual: &str) -> bool {
        let value = self.value.as_str();
        match self.op {
            "=" => actual == value,
            ">" => actual > value,
            ">=" => actual >= value,
            "<" => actual < value,
            _ => actual <= value,
        }
    }
}

impl Blob {
    /// Container names of an account, with their records' bodies.
    fn containers(
        &self,
        ctx: &RequestContext,
        account: &str,
    ) -> Vec<(String, Value, String, String)> {
        let marker = format!(
            "/storageaccounts/{}/blobservices/default/containers/",
            account.to_ascii_lowercase()
        );
        let mut out: Vec<(String, Value, String, String)> = self
            .engine()
            .list(&ctx.sandbox, CONTAINER, "/")
            .into_iter()
            .filter_map(|r| {
                let name = r.id.split_once(&marker)?.1.to_string();
                let tag = r.body["etag"].as_str().unwrap_or_default().to_string();
                let modified = http_date(r.updated);
                Some((name, r.body, tag, modified))
            })
            .collect();
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    pub(crate) fn account_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        account: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let method = input.method.as_str();
        let Some(record) = account_record(self.engine(), ctx, account) else {
            return Ok(no_account(method));
        };
        match op {
            "Service_GetAccountInfo" => Ok(account_info(self.engine(), ctx, account, input)),
            "Service_ListContainersSegment" => Ok(self.list_containers(ctx, account, input)),
            "Service_FilterBlobs" => Ok(self.find_by_tags(ctx, account, None, input)),
            "Service_GetStatistics" => {
                let sku = record["sku"]["name"].as_str().unwrap_or_default();
                if !sku.contains("_RA") {
                    return Ok(error(
                        method,
                        403,
                        "InsufficientAccountPermissions",
                        "The account being accessed does not have read access to geo-replicated data.",
                    ));
                }
                let now = http_date(self.host.clock.now());
                Ok(xml(200, format!("<?xml version=\"1.0\" encoding=\"utf-8\"?><StorageServiceStats><GeoReplication><Status>live</Status><LastSyncTime>{now}</LastSyncTime></GeoReplication></StorageServiceStats>")))
            }
            "Service_GetUserDelegationKey" => Ok(self.delegation_key(ctx, input)),
            _ => Err(CloudError::not_implemented("blob", op)),
        }
    }

    fn delegation_key(&self, ctx: &RequestContext, input: &OpInput) -> OpOutput {
        let method = input.method.as_str();
        if !header(input, "authorization").is_some_and(|a| a.starts_with("Bearer ")) {
            return error(
                method,
                403,
                "AuthenticationFailed",
                "A user delegation key needs an OAuth token.",
            );
        }
        let body = String::from_utf8_lossy(&input.raw).into_owned();
        let now = self.host.clock.now();
        let time = |name| {
            elements(&body, name)
                .first()
                .and_then(|t| time::OffsetDateTime::parse(t, &Rfc3339).ok())
        };
        let expiry = time("Expiry");
        let start = time("Start").unwrap_or(now);
        let Some(expiry) = expiry.filter(|e| *e > start && *e <= now + Duration::days(7)) else {
            return error(
                method,
                400,
                "InvalidXmlNodeValue",
                "The key expiry must be after its start and at most seven days ahead.",
            );
        };
        let format = |t: time::OffsetDateTime| {
            t.replace_nanosecond(0)
                .unwrap_or(t)
                .format(&Rfc3339)
                .unwrap_or_default()
        };
        let value = B64.encode(self.host.ids.alnum(32));
        let oid = esc(&ctx.principal.id);
        let tenant = self.host.ids.uuid();
        xml(200, format!("<?xml version=\"1.0\" encoding=\"utf-8\"?><UserDelegationKey><SignedOid>{oid}</SignedOid><SignedTid>{tenant}</SignedTid><SignedStart>{}</SignedStart><SignedExpiry>{}</SignedExpiry><SignedService>b</SignedService><SignedVersion>{VERSION}</SignedVersion><Value>{value}</Value></UserDelegationKey>", format(start), format(expiry)))
    }

    fn list_containers(&self, ctx: &RequestContext, account: &str, input: &OpInput) -> OpOutput {
        let prefix = input.query("prefix").unwrap_or_default();
        let marker = input.query("marker").unwrap_or_default();
        let max = input
            .query("maxresults")
            .and_then(|m| m.parse().ok())
            .unwrap_or(5000usize)
            .max(1);
        let include = input.query("include").unwrap_or_default();
        let has = |w: &str| include.split(',').any(|i| i.trim().eq_ignore_ascii_case(w));
        let now = self.host.clock.now();
        let mut rows: Vec<(String, String)> = self
            .containers(ctx, account)
            .into_iter()
            .map(|(name, body, tag, modified)| {
                let lease = crate::lease::read(
                    self.engine(),
                    &ctx.sandbox,
                    &crate::lease::key(&Objects::bucket_key(account, &name), None),
                    now,
                );
                let status = if lease.state.locked() { "locked" } else { "unlocked" };
                let metadata = if has("metadata") {
                    metadata_xml(&body["properties"]["metadata"])
                } else {
                    String::new()
                };
                let item = format!("<Container><Name>{}</Name><Properties><Last-Modified>{modified}</Last-Modified><Etag>{}</Etag><LeaseStatus>{status}</LeaseStatus><LeaseState>{}</LeaseState><HasImmutabilityPolicy>false</HasImmutabilityPolicy><HasLegalHold>false</HasLegalHold></Properties>{metadata}</Container>", esc(&name), esc(&tag), lease.state.name());
                (name, item)
            })
            .collect();
        if has("deleted") {
            for d in self.deleted_containers(ctx, account) {
                let item = format!("<Container><Name>{}</Name><Deleted>true</Deleted><Version>{}</Version><Properties><Last-Modified>{}</Last-Modified><Etag>{}</Etag><DeletedTime>{}</DeletedTime><RemainingRetentionDays>{}</RemainingRetentionDays></Properties></Container>", esc(&d.name), d.version, d.deleted_at, esc(&d.etag), d.deleted_at, d.days);
                rows.push((d.name, item));
            }
        }
        rows.retain(|(n, _)| n.starts_with(prefix) && n.as_str() > marker);
        rows.sort_by(|a, b| a.0.cmp(&b.0));
        let next = (rows.len() > max).then(|| rows[max - 1].0.clone());
        rows.truncate(max);
        let mut s = format!("<?xml version=\"1.0\" encoding=\"utf-8\"?><EnumerationResults ServiceEndpoint=\"https://{}.blob.core.windows.net/\">", esc(account));
        if !prefix.is_empty() {
            s.push_str(&format!("<Prefix>{}</Prefix>", esc(prefix)));
        }
        s.push_str("<Containers>");
        for (_, item) in rows {
            s.push_str(&item);
        }
        s.push_str("</Containers>");
        match next {
            Some(n) => s.push_str(&format!("<NextMarker>{}</NextMarker>", esc(&n))),
            None => s.push_str("<NextMarker />"),
        }
        s.push_str("</EnumerationResults>");
        xml(200, s)
    }

    pub(crate) fn find_by_tags(
        &self,
        ctx: &RequestContext,
        account: &str,
        only: Option<&str>,
        input: &OpInput,
    ) -> OpOutput {
        let method = input.method.as_str();
        let text = input.query("where").unwrap_or_default();
        let Some(terms) = expression(text) else {
            return error(
                method,
                400,
                "InvalidQueryParameterValue",
                "The tag filter expression is invalid.",
            );
        };
        let max = input
            .query("maxresults")
            .and_then(|m| m.parse().ok())
            .unwrap_or(5000usize)
            .max(1);
        let marker = input.query("marker").unwrap_or_default();
        let mut found: Vec<(String, String)> = Vec::new();
        let names: Vec<String> = match only {
            Some(c) => vec![c.to_string()],
            None => self
                .containers(ctx, account)
                .into_iter()
                .map(|c| c.0)
                .collect(),
        };
        for container in names {
            if terms
                .iter()
                .any(|t| t.key == "@container" && !t.holds(&container))
            {
                continue;
            }
            let key = Objects::bucket_key(account, &container);
            let q = ListQuery {
                max: usize::MAX,
                ..ListQuery::default()
            };
            for item in self.objects.engine.list(&ctx.sandbox, &key, &q).items {
                let tags = &item.version.meta["tags"];
                let matched = terms
                    .iter()
                    .filter(|t| t.key != "@container")
                    .all(|t| tags[&t.key].as_str().is_some_and(|v| t.holds(v)));
                let id = format!("{container}/{}", item.key);
                if item.version.delete_marker || !tags.is_object() || !matched {
                    continue;
                }
                if id.as_str() > marker {
                    let entry = format!("<Blob><Name>{}</Name><ContainerName>{}</ContainerName><Tags>{}</Tags></Blob>", esc(&item.key), esc(&container), tag_set(tags));
                    found.push((id, entry));
                }
            }
        }
        found.sort_by(|a, b| a.0.cmp(&b.0));
        let next = (found.len() > max).then(|| found[max - 1].0.clone());
        found.truncate(max);
        let mut s = format!("<?xml version=\"1.0\" encoding=\"utf-8\"?><EnumerationResults ServiceEndpoint=\"https://{}.blob.core.windows.net/\"><Where>{}</Where><Blobs>", esc(account), esc(text));
        for (_, entry) in found {
            s.push_str(&entry);
        }
        s.push_str("</Blobs>");
        match next {
            Some(n) => s.push_str(&format!("<NextMarker>{}</NextMarker>", esc(&n))),
            None => s.push_str("<NextMarker />"),
        }
        s.push_str("</EnumerationResults>");
        xml(200, s)
    }

    /// Blob Batch: each sub-request runs like a request of its own, so it is authorized and
    /// logged as one.
    pub(crate) async fn batch(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let method = input.method.as_str();
        let host = header(input, "host").unwrap_or_default().to_string();
        let bad = |message: &str| Ok(error(method, 400, "InvalidInput", message));
        let boundary = header(input, "content-type")
            .and_then(|c| c.split_once("boundary="))
            .map(|(_, b)| b.trim_matches('"').to_string());
        let Some(boundary) = boundary else {
            return bad("The batch has no multipart boundary.");
        };
        let body = String::from_utf8_lossy(&input.raw).into_owned();
        let parts: Vec<&str> = body
            .split(&format!("--{boundary}"))
            .skip(1)
            .take_while(|p| !p.starts_with("--"))
            .collect();
        if parts.is_empty() || parts.len() > MAX_BATCH {
            return bad("A batch holds between 1 and 256 requests.");
        }
        let depth = header(input, DEPTH_HEADER)
            .and_then(|d| d.parse::<u8>().ok())
            .unwrap_or(0);
        let answer = format!("batchresponse_{}", self.host.ids.uuid());
        let mut out = String::new();
        for (index, part) in parts.iter().enumerate() {
            let mut lines = part.lines().map(str::trim_end).skip_while(|l| l.is_empty());
            let mut content_id = index.to_string();
            for line in lines.by_ref() {
                if line.is_empty() {
                    break;
                }
                if let Some((k, v)) = line.split_once(':') {
                    if k.eq_ignore_ascii_case("content-id") {
                        content_id = v.trim().to_string();
                    }
                }
            }
            let request = lines.next().unwrap_or_default();
            let mut words = request.split(' ');
            let (verb, target) = (
                words.next().unwrap_or_default(),
                words.next().unwrap_or_default(),
            );
            let headers: Vec<(String, String)> = lines
                .take_while(|l| !l.is_empty())
                .filter_map(|l| l.split_once(':'))
                .map(|(k, v)| (k.to_ascii_lowercase(), v.trim().to_string()))
                .filter(|(k, _)| k != "host" && k != "content-length" && k != DEPTH_HEADER)
                .chain([("host".to_string(), host.clone())])
                .collect();
            let (path, query) = target.split_once('?').unwrap_or((target, ""));
            let query = mcle_sdk::util::parse_query(query);
            let tier = verb == "PUT" && query.iter().any(|(k, v)| k == "comp" && v == "tier");
            if !(verb == "DELETE" || tier) || !path.starts_with('/') {
                return bad("Only Delete Blob and Set Blob Tier can be batched.");
            }
            let call = InternalCall {
                cloud: ctx.cloud.clone(),
                target: CallTarget::Rest {
                    method: verb.to_string(),
                    path: path.to_string(),
                },
                sandbox: ctx.sandbox.clone(),
                principal: ctx.principal.clone(),
                scope: ctx.scope.clone(),
                query,
                headers,
                body: Value::Null,
                raw: Default::default(),
                origin: ResourceId::ArmId(format!("/{host}")),
                depth: depth + 1,
            };
            let (status, headers, text) = match self.host.invoker()?.call(call).await {
                Ok(r) => {
                    let text = match &r.body {
                        Body::Text { data, .. } => data.clone(),
                        _ => String::new(),
                    };
                    (r.status, r.headers, text)
                }
                Err(e) => (
                    e.http_status,
                    vec![("x-ms-error-code".to_string(), e.code.clone())],
                    String::new(),
                ),
            };
            let reason = match status {
                200 => "OK",
                202 => "Accepted",
                400 => "Bad Request",
                403 => "Forbidden",
                404 => "Not Found",
                409 => "Conflict",
                412 => "Precondition Failed",
                _ => "Error",
            };
            out.push_str(&format!("--{answer}\r\nContent-Type: application/http\r\nContent-ID: {content_id}\r\n\r\nHTTP/1.1 {status} {reason}\r\n"));
            for (k, v) in headers {
                out.push_str(&format!("{k}: {v}\r\n"));
            }
            out.push_str(&format!("Content-Length: {}\r\n\r\n{text}\r\n", text.len()));
        }
        out.push_str(&format!("--{answer}--\r\n"));
        let mut response = OpOutput::empty(202);
        response.body = Body::Text {
            content_type: format!("multipart/mixed; boundary={answer}"),
            data: out,
        };
        response
            .headers
            .push(("x-ms-version".into(), VERSION.into()));
        Ok(response)
    }

    /// Moves a container's blobs, snapshots and soft-deleted blobs to another bucket.
    pub(crate) fn move_bucket(
        &self,
        ctx: &RequestContext,
        from: &str,
        to: &str,
    ) -> Result<(), CloudError> {
        let sb = &ctx.sandbox;
        let engine = &self.objects.engine;
        let q = ListQuery {
            max: usize::MAX,
            ..ListQuery::default()
        };
        for suffix in ["", "\u{2}snapshots", "\u{2}deleted"] {
            let (from, to) = (format!("{from}{suffix}"), format!("{to}{suffix}"));
            let mut keys: Vec<String> = engine
                .list_versions(sb, &from, &q)
                .items
                .into_iter()
                .map(|i| i.key)
                .collect();
            keys.dedup();
            for key in keys {
                if let Some(entry) = engine.entry(sb, &from, &key) {
                    engine
                        .adopt(sb, &to, &key, &entry)
                        .map_err(crate::objects::store)?;
                }
            }
            engine.purge(sb, &from);
        }
        Ok(())
    }

    pub(crate) fn versioning(&self, ctx: &RequestContext, account: &str) -> Versioning {
        Objects::versioning(self.engine(), &ctx.sandbox, account)
    }
}

pub(crate) fn metadata_xml(metadata: &Value) -> String {
    let mut s = String::from("<Metadata>");
    for (k, v) in metadata.as_object().into_iter().flatten() {
        s.push_str(&format!(
            "<{k}>{}</{k}>",
            esc(v.as_str().unwrap_or_default())
        ));
    }
    s.push_str("</Metadata>");
    s
}

/// The `<SignedIdentifiers>` of a Set Container ACL body, at most five.
pub(crate) fn signed_identifiers(body: &str) -> Option<Vec<Value>> {
    let entries = elements(body, "SignedIdentifier");
    if entries.len() > 5 {
        return None;
    }
    entries
        .into_iter()
        .map(|e| {
            let text = |n| elements(e, n).first().map(|s| unesc(s));
            let id = text("Id").filter(|i| !i.is_empty() && i.len() <= 64)?;
            Some(serde_json::json!({
                "id": id,
                "start": text("Start"),
                "expiry": text("Expiry"),
                "permission": text("Permission"),
            }))
        })
        .collect()
}

pub(crate) fn signed_identifiers_xml(stored: &Value) -> String {
    let mut s = String::from("<?xml version=\"1.0\" encoding=\"utf-8\"?><SignedIdentifiers>");
    for e in stored.as_array().into_iter().flatten() {
        s.push_str(&format!(
            "<SignedIdentifier><Id>{}</Id><AccessPolicy>",
            esc(e["id"].as_str().unwrap_or_default())
        ));
        for (key, tag) in [
            ("start", "Start"),
            ("expiry", "Expiry"),
            ("permission", "Permission"),
        ] {
            if let Some(v) = e[key].as_str() {
                s.push_str(&format!("<{tag}>{}</{tag}>", esc(v)));
            }
        }
        s.push_str("</AccessPolicy></SignedIdentifier>");
    }
    s.push_str("</SignedIdentifiers>");
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tag_expressions() {
        let t = expression("\"a b\"='x y' AND @container='c' and n>='2'").unwrap_or_default();
        assert_eq!(t.len(), 3);
        assert_eq!((t[0].key.as_str(), t[0].op), ("a b", "="));
        assert!(t[2].holds("3") && !t[2].holds("1"));
        assert_eq!(expression("a='1' OR b='2'"), None);
    }
}
