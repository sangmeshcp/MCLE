#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

mod extra;

use mcle_cloud_aws::query::xml_output;
use mcle_cloud_aws::xml;
use mcle_engine_dns::{DnsEngine, RecordSet};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    Scope, ServiceFacade, ServiceManifest, Store,
};
use serde_json::{json, Map, Value};
use std::sync::Arc;
use time::format_description::well_known::Rfc3339;

const NS: &str = "https://route53.amazonaws.com/doc/2013-04-01/";

/// Hosted zones and record sets, stored in wire form (element names as keys).
pub struct Route53 {
    host: Host,
    dns: DnsEngine,
    zones: Store<Value>,
    records: Store<Value>,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Route53 {
        host: host.clone(),
        dns: DnsEngine::new(host),
        zones: Store::new(host.state.clone(), "aws-route53-zones"),
        records: Store::new(host.state.clone(), "aws-route53-records"),
    })
}

fn err(kind: ErrorKind, code: &str, msg: impl Into<String>) -> CloudError {
    CloudError::new(kind, msg.into()).with_code(code)
}

fn no_zone(id: &str) -> CloudError {
    err(
        ErrorKind::NotFound,
        "NoSuchHostedZone",
        format!("No hosted zone found with ID: {id}"),
    )
}

fn invalid_batch(msg: impl Into<String>) -> CloudError {
    err(ErrorKind::InvalidArgument, "InvalidChangeBatch", msg)
}

/// Items of a wire-form list `{Item: obj | [obj, …]}`.
fn items(v: Option<&Value>, item: &str) -> Vec<Value> {
    match v.and_then(|v| v.get(item)) {
        Some(Value::Array(a)) => a.clone(),
        Some(Value::Null) | None => vec![],
        Some(one) => vec![one.clone()],
    }
}

/// Fully qualified, lower-case, with `\052` unescaped to `*`.
fn fqdn(name: &str) -> String {
    let n = name.replace("\\052", "*").to_ascii_lowercase();
    if n.ends_with('.') {
        n
    } else {
        format!("{n}.")
    }
}

/// Route 53 orders record sets by name with labels reversed, then by type.
fn order_key(name: &str, ty: &str) -> (Vec<String>, String) {
    let labels = name
        .trim_end_matches('.')
        .split('.')
        .rev()
        .map(str::to_string)
        .collect();
    (labels, ty.to_string())
}

fn strip_id(id: &str) -> &str {
    id.rsplit('/').next().unwrap_or(id)
}

fn style(wire: bool) -> xml::Style<'static> {
    xml::Style {
        default_item: "member",
        hint: &|_| None,
        rename: xml::same,
        wire,
    }
}

fn respond(status: u16, root: &str, body: &Value) -> OpOutput {
    xml_output(
        status,
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<{root} xmlns=\"{NS}\">{}</{root}>",
            xml::members(body, &style(true))
        ),
    )
}

impl Route53 {
    fn account(ctx: &RequestContext) -> String {
        match &ctx.scope {
            Scope::Aws { account, .. } => account.clone(),
            _ => "000000000000".into(),
        }
    }

    fn now(&self) -> String {
        self.host
            .clock
            .now()
            .replace_nanosecond(0)
            .unwrap_or(self.host.clock.now())
            .format(&Rfc3339)
            .unwrap_or_default()
    }

    fn change_info(&self, status: &str) -> Value {
        json!({
            "Id": format!("/change/C{}", self.host.ids.alnum(20).to_ascii_uppercase()),
            "Status": status,
            "SubmittedAt": self.now(),
        })
    }

    fn zone_key(ctx: &RequestContext, id: &str) -> String {
        format!("{}/{}", Self::account(ctx), strip_id(id))
    }

    fn zone(&self, ctx: &RequestContext, id: &str) -> Result<Value, CloudError> {
        self.zones
            .get(&ctx.sandbox, &Self::zone_key(ctx, id))
            .ok_or_else(|| no_zone(strip_id(id)))
    }

    fn record_prefix(ctx: &RequestContext, zone: &str) -> String {
        format!("{}/{}/", Self::account(ctx), strip_id(zone))
    }

    fn record_key(ctx: &RequestContext, zone: &str, rr: &Value) -> String {
        let s = |k: &str| rr.get(k).and_then(Value::as_str).unwrap_or_default();
        format!(
            "{}{}|{}|{}",
            Self::record_prefix(ctx, zone),
            s("Name"),
            s("Type"),
            s("SetIdentifier")
        )
    }

    fn record_sets(&self, ctx: &RequestContext, zone: &str) -> Vec<Value> {
        let mut all: Vec<Value> = self
            .records
            .list(&ctx.sandbox, &Self::record_prefix(ctx, zone))
            .into_iter()
            .map(|(_, v)| v)
            .collect();
        all.sort_by_key(|r| {
            order_key(
                r["Name"].as_str().unwrap_or_default(),
                r["Type"].as_str().unwrap_or_default(),
            )
        });
        all
    }

    /// Publishes the account's zones to the DNS server. Alias records are served as CNAMEs to
    /// their target.
    fn publish(&self, ctx: &RequestContext) -> Result<(), CloudError> {
        let account = Self::account(ctx);
        let prefix = format!("aws/{account}/");
        let live: Vec<(String, Value)> = self.zones.list(&ctx.sandbox, &format!("{account}/"));
        for (key, _) in self.dns.zones(&ctx.sandbox) {
            let id = key.strip_prefix(&prefix).unwrap_or_default();
            if key.starts_with(&prefix) && !live.iter().any(|(k, _)| k.ends_with(&format!("/{id}")))
            {
                self.dns.delete_zone(&ctx.sandbox, &key);
            }
        }
        for (key, z) in live {
            let id = key.rsplit('/').next().unwrap_or_default();
            let hz = &z["HostedZone"];
            let private = hz["Config"]["PrivateZone"].as_str() == Some("true")
                || hz["Config"]["PrivateZone"] == json!(true);
            let records = self
                .record_sets(ctx, id)
                .iter()
                .filter_map(|r| {
                    let name = fqdn(r["Name"].as_str()?);
                    let ttl = r["TTL"]
                        .as_str()
                        .and_then(|t| t.parse().ok())
                        .or(r["TTL"].as_u64().and_then(|t| u32::try_from(t).ok()))
                        .unwrap_or(300);
                    if let Some(target) = r["AliasTarget"]["DNSName"].as_str() {
                        return Some(RecordSet::new(&name, "CNAME", 60, vec![fqdn(target)]));
                    }
                    let values = items(r.get("ResourceRecords"), "ResourceRecord")
                        .iter()
                        .filter_map(|v| v["Value"].as_str().map(str::to_string))
                        .collect();
                    Some(RecordSet::new(&name, r["Type"].as_str()?, ttl, values))
                })
                .collect();
            self.dns.put_zone(
                &ctx.sandbox,
                &format!("{prefix}{id}"),
                hz["Name"].as_str().unwrap_or_default(),
                private,
                records,
            )?;
        }
        Ok(())
    }

    fn create_zone(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput, CloudError> {
        let req = input
            .body
            .get("CreateHostedZoneRequest")
            .unwrap_or(&input.body);
        let name = req
            .get("Name")
            .and_then(Value::as_str)
            .filter(|n| !n.is_empty())
            .ok_or_else(|| {
                err(
                    ErrorKind::InvalidArgument,
                    "InvalidInput",
                    "Name is required",
                )
            })?;
        let caller_ref = req
            .get("CallerReference")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let account = Self::account(ctx);
        let taken = self
            .zones
            .list(&ctx.sandbox, &format!("{account}/"))
            .into_iter()
            .any(|(_, z)| z["HostedZone"]["CallerReference"] == caller_ref);
        if taken {
            return Err(err(
                ErrorKind::Conflict,
                "HostedZoneAlreadyExists",
                format!("A hosted zone has already been created with the specified caller reference: {caller_ref}"),
            ));
        }
        let vpc = req.get("VPC").filter(|v| v.is_object()).cloned();
        let config = req.get("HostedZoneConfig");
        let id = format!("Z{}", self.host.ids.alnum(20).to_ascii_uppercase());
        let name = fqdn(name);
        let mut hz_config = Map::new();
        if let Some(c) = config.and_then(|c| c.get("Comment")) {
            hz_config.insert("Comment".into(), c.clone());
        }
        hz_config.insert("PrivateZone".into(), json!(vpc.is_some()));
        let ns: Vec<Value> = (1..=4)
            .map(|i| {
                json!(format!(
                    "ns-{}.awsdns-{:02}.mcle.test",
                    100 * i + id.len(),
                    i
                ))
            })
            .collect();
        let delegation = match req.get("DelegationSetId").and_then(Value::as_str) {
            Some(d) => Some(self.delegation_of(ctx, d)?),
            None => None,
        };
        let ns: Vec<Value> = match &delegation {
            Some(d) => items(d.get("NameServers"), "NameServer"),
            None => ns,
        };
        let mut zone = json!({
            "HostedZone": {
                "Id": format!("/hostedzone/{id}"),
                "Name": name,
                "CallerReference": caller_ref,
                "Config": hz_config,
            },
            "Tags": [],
        });
        if let Some(v) = &vpc {
            zone["VPCs"] = json!({ "VPC": [v] });
        } else {
            zone["DelegationSet"] = json!({ "NameServers": { "NameServer": ns } });
        }
        if let Some(d) = &delegation {
            zone["DelegationSetId"] = d["Id"].clone();
            zone["DelegationSet"]["Id"] = d["Id"].clone();
        }
        let soa = format!(
            "{} awsdns-hostmaster.amazon.com. 1 7200 900 1209600 86400",
            ns[0].as_str().unwrap_or_default()
        );
        let defaults = [
            (
                "NS",
                "172800",
                ns.iter().map(|n| json!({"Value": n})).collect::<Vec<_>>(),
            ),
            ("SOA", "900", vec![json!({"Value": soa})]),
        ];
        for (ty, ttl, values) in defaults {
            let rr = json!({
                "Name": name, "Type": ty, "TTL": ttl,
                "ResourceRecords": { "ResourceRecord": values },
            });
            self.records
                .put(&ctx.sandbox, &Self::record_key(ctx, &id, &rr), &rr)?;
        }
        self.zones
            .put(&ctx.sandbox, &Self::zone_key(ctx, &id), &zone)?;
        let mut out = self.zone_view(ctx, &zone);
        out["ChangeInfo"] = self.change_info("INSYNC");
        if let Some(v) = vpc {
            out["VPC"] = v;
        }
        Ok(respond(201, "CreateHostedZoneResponse", &out).with_header(
            "location",
            format!("{}/2013-04-01/hostedzone/{id}", ctx.public_base_url),
        ))
    }

    fn zone_view(&self, ctx: &RequestContext, zone: &Value) -> Value {
        let mut hz = zone["HostedZone"].clone();
        let id = hz["Id"].as_str().unwrap_or_default().to_string();
        hz["ResourceRecordSetCount"] = json!(self.record_sets(ctx, &id).len());
        let mut out = json!({ "HostedZone": hz });
        for k in ["DelegationSet", "VPCs"] {
            if let Some(v) = zone.get(k) {
                out[k] = v.clone();
            }
        }
        out
    }

    fn change_records(
        &self,
        ctx: &RequestContext,
        zone_id: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let zone = self.zone(ctx, zone_id)?;
        let zone_name = zone["HostedZone"]["Name"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let req = input
            .body
            .get("ChangeResourceRecordSetsRequest")
            .unwrap_or(&input.body);
        let changes = items(req.pointer("/ChangeBatch/Changes"), "Change");
        if changes.is_empty() {
            return Err(invalid_batch(
                "ChangeBatch must contain at least one change",
            ));
        }
        let mut writes: Vec<(String, Option<Value>)> = vec![];
        for c in &changes {
            let action = c["Action"].as_str().unwrap_or_default();
            let mut rr = c.get("ResourceRecordSet").cloned().unwrap_or(json!({}));
            let name = fqdn(rr["Name"].as_str().unwrap_or_default());
            if name != zone_name && !name.ends_with(&format!(".{zone_name}")) {
                return Err(invalid_batch(format!(
                    "RRSet with DNS name {name} is not permitted in zone {zone_name}"
                )));
            }
            rr["Name"] = json!(name);
            if let Some(o) = rr.as_object_mut() {
                let records = items(o.get("ResourceRecords"), "ResourceRecord");
                if records.is_empty() {
                    o.remove("ResourceRecords");
                } else {
                    o.insert(
                        "ResourceRecords".into(),
                        json!({ "ResourceRecord": records }),
                    );
                }
            }
            let key = Self::record_key(ctx, zone_id, &rr);
            let pending = writes
                .iter()
                .rev()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| v.clone());
            let existing = pending.unwrap_or_else(|| self.records.get(&ctx.sandbox, &key));
            let ty = rr["Type"].as_str().unwrap_or_default();
            match action {
                "CREATE" if existing.is_some() => {
                    return Err(invalid_batch(format!(
                        "Tried to create resource record set [name='{name}', type='{ty}'] but it already exists"
                    )))
                }
                "DELETE" if existing.is_none() => {
                    return Err(invalid_batch(format!(
                        "Tried to delete resource record set [name='{name}', type='{ty}'] but it was not found"
                    )))
                }
                "DELETE" if name == zone_name && matches!(ty, "SOA" | "NS") => {
                    return Err(invalid_batch(format!(
                        "A HostedZone must contain at least one {ty} record for the zone itself."
                    )))
                }
                "DELETE" => writes.push((key, None)),
                "CREATE" | "UPSERT" => writes.push((key, Some(rr))),
                other => return Err(invalid_batch(format!("Unknown change action `{other}`"))),
            }
        }
        for (key, v) in writes {
            match v {
                Some(rr) => self.records.put(&ctx.sandbox, &key, &rr)?,
                None => {
                    self.records.delete(&ctx.sandbox, &key);
                }
            }
        }
        Ok(respond(
            200,
            "ChangeResourceRecordSetsResponse",
            &json!({ "ChangeInfo": self.change_info("INSYNC") }),
        ))
    }

    fn list_records(
        &self,
        ctx: &RequestContext,
        zone_id: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        self.zone(ctx, zone_id)?;
        let max: usize = input
            .query("maxitems")
            .and_then(|m| m.parse().ok())
            .unwrap_or(300)
            .clamp(1, 300);
        let start = input
            .query("name")
            .map(|n| order_key(&fqdn(n), input.query("type").unwrap_or_default()));
        let all: Vec<Value> = self
            .record_sets(ctx, zone_id)
            .into_iter()
            .filter(|r| {
                start.as_ref().is_none_or(|s| {
                    order_key(
                        r["Name"].as_str().unwrap_or_default(),
                        r["Type"].as_str().unwrap_or_default(),
                    ) >= *s
                })
            })
            .collect();
        let truncated = all.len() > max;
        let mut out = json!({
            "ResourceRecordSets": { "ResourceRecordSet": all.iter().take(max).cloned().collect::<Vec<_>>() },
            "IsTruncated": truncated,
            "MaxItems": max.to_string(),
        });
        if let Some(next) = all.get(max).filter(|_| truncated) {
            out["NextRecordName"] = next["Name"].clone();
            out["NextRecordType"] = next["Type"].clone();
        }
        Ok(respond(200, "ListResourceRecordSetsResponse", &out))
    }

    /// `ListTagsForResources`: the tag sets of up to ten zones or health checks.
    fn tag_sets(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput, CloudError> {
        let ty = input.param("ResourceType").unwrap_or_default().to_string();
        let req = input
            .body
            .get("ListTagsForResourcesRequest")
            .unwrap_or(&input.body);
        let ids = items(req.get("ResourceIds"), "ResourceId");
        if ids.is_empty() || ids.len() > 10 {
            return Err(err(
                ErrorKind::InvalidArgument,
                "InvalidInput",
                "Between 1 and 10 resource ids are required",
            ));
        }
        let mut sets = Vec::new();
        for id in ids.iter().filter_map(Value::as_str) {
            let found = match ty.as_str() {
                "healthcheck" => {
                    let (checks, account) = self.owned(ctx, "aws-route53-healthchecks");
                    checks
                        .get(&ctx.sandbox, &format!("{account}{id}"))
                        .ok_or_else(|| {
                            err(
                                ErrorKind::NotFound,
                                "NoSuchHealthCheck",
                                format!("No health check found with ID: {id}"),
                            )
                        })?
                }
                "hostedzone" => self.zone(ctx, id)?,
                _ => {
                    return Err(err(
                        ErrorKind::InvalidArgument,
                        "InvalidInput",
                        format!("Tagging resource type `{ty}` is not supported"),
                    ))
                }
            };
            sets.push(json!({
                "ResourceType": ty,
                "ResourceId": strip_id(id),
                "Tags": { "Tag": found["Tags"].as_array().cloned().unwrap_or_default() },
            }));
        }
        Ok(respond(
            200,
            "ListTagsForResourcesResponse",
            &json!({ "ResourceTagSets": { "ResourceTagSet": sets } }),
        ))
    }

    fn tags(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        change: bool,
    ) -> Result<OpOutput, CloudError> {
        let ty = input.param("ResourceType").unwrap_or_default().to_string();
        let id = input.param("ResourceId").unwrap_or_default().to_string();
        if !matches!(ty.as_str(), "hostedzone" | "healthcheck") {
            return Err(err(
                ErrorKind::InvalidArgument,
                "InvalidInput",
                format!("Tagging resource type `{ty}` is not supported"),
            ));
        }
        let (checks, account) = self.owned(ctx, "aws-route53-healthchecks");
        let check_key = format!("{account}{id}");
        let health = ty == "healthcheck";
        let mut zone = match health {
            true => checks.get(&ctx.sandbox, &check_key).ok_or_else(|| {
                err(
                    ErrorKind::NotFound,
                    "NoSuchHealthCheck",
                    format!("No health check found with ID: {id}"),
                )
            })?,
            false => self.zone(ctx, &id)?,
        };
        let mut tags = zone["Tags"].as_array().cloned().unwrap_or_default();
        if change {
            let req = input
                .body
                .get("ChangeTagsForResourceRequest")
                .unwrap_or(&input.body);
            let remove: Vec<Value> = items(req.get("RemoveTagKeys"), "Key");
            let add = items(req.get("AddTags"), "Tag");
            tags.retain(|t| {
                !remove.contains(&t["Key"]) && !add.iter().any(|a| a["Key"] == t["Key"])
            });
            tags.extend(add);
            zone["Tags"] = json!(tags);
            match health {
                true => checks.put(&ctx.sandbox, &check_key, &zone)?,
                false => self
                    .zones
                    .put(&ctx.sandbox, &Self::zone_key(ctx, &id), &zone)?,
            }
            return Ok(respond(200, "ChangeTagsForResourceResponse", &json!({})));
        }
        Ok(respond(
            200,
            "ListTagsForResourceResponse",
            &json!({ "ResourceTagSet": {
                "ResourceType": ty,
                "ResourceId": strip_id(&id),
                "Tags": { "Tag": tags },
            }}),
        ))
    }
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for Route53 {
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
        let id = input
            .param("Id")
            .or(input.param("HostedZoneId"))
            .unwrap_or_default()
            .to_string();
        let out = self.serve(ctx, meta.name, &id, &input)?;
        if matches!(
            meta.name,
            "CreateHostedZone" | "DeleteHostedZone" | "ChangeResourceRecordSets"
        ) {
            self.publish(ctx)?;
        }
        Ok(out)
    }
}

impl Route53 {
    fn serve(
        &self,
        ctx: &RequestContext,
        name: &str,
        id: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        if let Some(done) = self.extra(ctx, name, input) {
            return done;
        }
        match name {
            "CreateHostedZone" => self.create_zone(ctx, input),
            "GetHostedZone" => {
                let zone = self.zone(ctx, id)?;
                Ok(respond(
                    200,
                    "GetHostedZoneResponse",
                    &self.zone_view(ctx, &zone),
                ))
            }
            "ListHostedZones" => {
                let mut zones: Vec<Value> = self
                    .zones
                    .list(&ctx.sandbox, &format!("{}/", Self::account(ctx)))
                    .into_iter()
                    .map(|(_, z)| self.zone_view(ctx, &z)["HostedZone"].clone())
                    .collect();
                zones.sort_by(|a, b| a["Name"].as_str().cmp(&b["Name"].as_str()));
                Ok(respond(
                    200,
                    "ListHostedZonesResponse",
                    &json!({
                        "HostedZones": { "HostedZone": zones },
                        "Marker": "",
                        "IsTruncated": false,
                        "MaxItems": "100",
                    }),
                ))
            }
            "UpdateHostedZoneComment" => {
                let mut zone = self.zone(ctx, id)?;
                let req = input
                    .body
                    .get("UpdateHostedZoneCommentRequest")
                    .unwrap_or(&input.body);
                zone["HostedZone"]["Config"]["Comment"] =
                    req.get("Comment").cloned().unwrap_or(json!(""));
                self.zones
                    .put(&ctx.sandbox, &Self::zone_key(ctx, id), &zone)?;
                Ok(respond(
                    200,
                    "UpdateHostedZoneCommentResponse",
                    &json!({ "HostedZone": self.zone_view(ctx, &zone)["HostedZone"] }),
                ))
            }
            "DeleteHostedZone" => {
                let zone = self.zone(ctx, id)?;
                let name = zone["HostedZone"]["Name"].as_str().unwrap_or_default();
                let records = self.record_sets(ctx, id);
                let custom = records.iter().any(|r| {
                    r["Name"] != name || !matches!(r["Type"].as_str(), Some("SOA" | "NS"))
                });
                if custom {
                    return Err(err(
                        ErrorKind::Conflict,
                        "HostedZoneNotEmpty",
                        "The specified hosted zone contains non-required resource record sets and so cannot be deleted.",
                    ));
                }
                for r in &records {
                    self.records
                        .delete(&ctx.sandbox, &Self::record_key(ctx, id, r));
                }
                self.zones.delete(&ctx.sandbox, &Self::zone_key(ctx, id));
                Ok(respond(
                    200,
                    "DeleteHostedZoneResponse",
                    &json!({ "ChangeInfo": self.change_info("INSYNC") }),
                ))
            }
            "GetChange" => Ok(respond(
                200,
                "GetChangeResponse",
                &json!({ "ChangeInfo": {
                    "Id": format!("/change/{}", strip_id(id)),
                    "Status": "INSYNC",
                    "SubmittedAt": self.now(),
                }}),
            )),
            "ChangeResourceRecordSets" => self.change_records(ctx, id, input),
            "ListResourceRecordSets" => self.list_records(ctx, id, input),
            "ChangeTagsForResource" => self.tags(ctx, input, true),
            "ListTagsForResource" => self.tags(ctx, input, false),
            "ListTagsForResources" => self.tag_sets(ctx, input),
            _ => Err(CloudError::not_implemented(&ctx.service, &ctx.op)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orders_by_reversed_labels() {
        assert!(order_key("b.example.com.", "A") < order_key("a.b.example.com.", "A"));
        assert!(order_key("example.com.", "NS") < order_key("example.com.", "SOA"));
        assert!(order_key("example.com.", "SOA") < order_key("a.example.com.", ""));
        assert_eq!(fqdn("WWW.Example.com"), "www.example.com.");
        assert_eq!(fqdn("\\052.example.com."), "*.example.com.");
    }
}
