#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

mod edge;
mod jsfn;
mod managed;
mod rules;
mod testfn;
mod validate;

use base64::Engine as _;
use mcle_cloud_aws::{query::xml_output, targets, xml};
use mcle_engine_crud::CrudEngine;
use mcle_sdk::crud::{CrudRecord, CrudTarget};
use mcle_sdk::{
    error::ErrorKind, Body, CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput,
    RequestContext, RouteTable, Scope, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Map, Value};
use std::sync::Arc;
use time::format_description::well_known::Rfc3339;

const NS: &str = "http://cloudfront.amazonaws.com/doc/2020-05-31/";
const API: &str = "https://cloudfront.amazonaws.com/2020-05-31";

/// Distributions, origin access identities and controls, cache, origin request and response
/// headers policies, functions (development and live stages), invalidations and tags.
/// Config documents are kept as sent and returned unchanged; every change needs the current
/// `ETag` in `If-Match`. Distributions deploy at once.
pub struct CloudFront {
    engine: CrudEngine,
    host: Host,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let _ = adapter;
    Arc::new(CloudFront {
        engine: CrudEngine::new(host),
        host: host.clone(),
    })
}

/// A resource kept as one config document.
#[derive(Clone, Copy)]
pub(crate) struct Kind {
    /// Record type, also the path segment after `/2020-05-31/`.
    ty: &'static str,
    /// Operation noun (`Create<noun>`, `Get<noun>Config`, …).
    noun: &'static str,
    config: &'static str,
    not_found: &'static str,
    /// Error when another resource of this kind has the same config `Name`.
    duplicate: Option<&'static str>,
    list_root: &'static str,
    summary: &'static str,
    plural: &'static str,
}

const DISTRIBUTION: Kind = Kind {
    ty: "distribution",
    noun: "Distribution",
    config: "DistributionConfig",
    not_found: "NoSuchDistribution",
    duplicate: None,
    list_root: "DistributionList",
    summary: "DistributionSummary",
    plural: "Distributions",
};
pub(crate) const OAI: Kind = Kind {
    ty: "origin-access-identity/cloudfront",
    noun: "CloudFrontOriginAccessIdentity",
    config: "CloudFrontOriginAccessIdentityConfig",
    not_found: "NoSuchCloudFrontOriginAccessIdentity",
    duplicate: None,
    list_root: "CloudFrontOriginAccessIdentityList",
    summary: "CloudFrontOriginAccessIdentitySummary",
    plural: "CloudFrontOriginAccessIdentities",
};
pub(crate) const OAC: Kind = Kind {
    ty: "origin-access-control",
    noun: "OriginAccessControl",
    config: "OriginAccessControlConfig",
    not_found: "NoSuchOriginAccessControl",
    duplicate: Some("OriginAccessControlAlreadyExists"),
    list_root: "OriginAccessControlList",
    summary: "OriginAccessControlSummary",
    plural: "OriginAccessControls",
};
pub(crate) const CACHE_POLICY: Kind = Kind {
    ty: "cache-policy",
    noun: "CachePolicy",
    config: "CachePolicyConfig",
    not_found: "NoSuchCachePolicy",
    duplicate: Some("CachePolicyAlreadyExists"),
    list_root: "CachePolicyList",
    summary: "CachePolicySummary",
    plural: "CachePolicies",
};
pub(crate) const ORIGIN_REQUEST_POLICY: Kind = Kind {
    ty: "origin-request-policy",
    noun: "OriginRequestPolicy",
    config: "OriginRequestPolicyConfig",
    not_found: "NoSuchOriginRequestPolicy",
    duplicate: Some("OriginRequestPolicyAlreadyExists"),
    list_root: "OriginRequestPolicyList",
    summary: "OriginRequestPolicySummary",
    plural: "OriginRequestPolicies",
};
pub(crate) const RESPONSE_HEADERS_POLICY: Kind = Kind {
    ty: "response-headers-policy",
    noun: "ResponseHeadersPolicy",
    config: "ResponseHeadersPolicyConfig",
    not_found: "NoSuchResponseHeadersPolicy",
    duplicate: Some("ResponseHeadersPolicyAlreadyExists"),
    list_root: "ResponseHeadersPolicyList",
    summary: "ResponseHeadersPolicySummary",
    plural: "ResponseHeadersPolicies",
};
const PUBLIC_KEY: Kind = Kind {
    ty: "public-key",
    noun: "PublicKey",
    config: "PublicKeyConfig",
    not_found: "NoSuchPublicKey",
    duplicate: Some("PublicKeyAlreadyExists"),
    list_root: "PublicKeyList",
    summary: "PublicKeySummary",
    plural: "PublicKeys",
};
const KEY_GROUP: Kind = Kind {
    ty: "key-group",
    noun: "KeyGroup",
    config: "KeyGroupConfig",
    not_found: "NoSuchResource",
    duplicate: Some("KeyGroupAlreadyExists"),
    list_root: "KeyGroupList",
    summary: "KeyGroupSummary",
    plural: "KeyGroups",
};
const KINDS: [Kind; 8] = [
    PUBLIC_KEY,
    KEY_GROUP,
    DISTRIBUTION,
    OAI,
    OAC,
    CACHE_POLICY,
    ORIGIN_REQUEST_POLICY,
    RESPONSE_HEADERS_POLICY,
];
const FUNCTION: &str = "function";
const KVS: &str = jsfn::KVS;
const INVALIDATION: &str = "invalidation";
const TAGS: &str = "tags";

fn err(status: u16, code: &str, msg: impl Into<String>) -> CloudError {
    let kind = match status {
        404 => ErrorKind::NotFound,
        409 => ErrorKind::Conflict,
        412 => ErrorKind::Conflict,
        _ => ErrorKind::InvalidArgument,
    };
    CloudError::new(kind, msg)
        .with_code(code)
        .with_status(status)
}

fn style() -> xml::Style<'static> {
    xml::Style {
        default_item: "member",
        hint: &|_| None,
        rename: xml::same,
        wire: true,
    }
}

fn document(status: u16, root: &str, body: &Value) -> OpOutput {
    xml_output(
        status,
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<{root} xmlns=\"{NS}\">{}</{root}>",
            xml::members(body, &style())
        ),
    )
}

fn str_of<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or_default()
}

/// Items of a CloudFront list (`<Items><Tag>…</Tag></Items>`), which parses as an object for
/// one element, an array for several and an empty string for none.
fn items(list: &Value, item: &str) -> Vec<Value> {
    match list.get("Items").and_then(|i| i.get(item)) {
        Some(Value::Array(a)) => a.clone(),
        Some(v @ Value::Object(_)) => vec![v.clone()],
        Some(v @ Value::String(s)) if !s.is_empty() => vec![v.clone()],
        _ => vec![],
    }
}

fn quantity_list(item: &str, values: Vec<Value>) -> Value {
    let n = values.len();
    if n == 0 {
        json!({ "Quantity": 0, "Items": "" })
    } else {
        json!({ "Quantity": n, "Items": { item: values } })
    }
}

fn fill(target: &mut Value, defaults: Value) {
    let (Some(t), Value::Object(d)) = (target.as_object_mut(), defaults) else {
        return;
    };
    for (k, v) in d {
        let slot = t.entry(k).or_insert(Value::Null);
        if slot.is_null() {
            *slot = v;
        } else if v.is_object() {
            fill(slot, v);
        }
    }
}

/// Members CloudFront always returns, even when the request left them out.
fn normalize(kind: Kind, mut config: Value) -> Value {
    if kind.noun != "Distribution" {
        return config;
    }
    let empty = json!({ "Quantity": 0 });
    fill(
        &mut config,
        json!({
            "Aliases": empty, "OriginGroups": empty, "CacheBehaviors": empty,
            "CustomErrorResponses": empty, "Comment": "", "DefaultRootObject": "",
            "PriceClass": "PriceClass_All", "HttpVersion": "http2", "IsIPV6Enabled": "false",
            "WebACLId": "", "Staging": "false", "ContinuousDeploymentPolicyId": "",
            "Logging": { "Enabled": "false", "IncludeCookies": "false", "Bucket": "", "Prefix": "" },
            "Restrictions": { "GeoRestriction": { "RestrictionType": "none", "Quantity": 0 } },
            "ViewerCertificate": {
                "CloudFrontDefaultCertificate": "true",
                "MinimumProtocolVersion": "TLSv1",
                "CertificateSource": "cloudfront",
            },
        }),
    );
    if let Some(origins) = config.pointer_mut("/Origins/Items/Origin") {
        let list = match origins {
            Value::Array(a) => a.as_mut_slice(),
            o => std::slice::from_mut(o),
        };
        for o in list {
            fill(
                o,
                json!({
                    "OriginPath": "", "CustomHeaders": empty, "ConnectionAttempts": 3,
                    "ConnectionTimeout": 10, "OriginAccessControlId": "",
                    "OriginShield": { "Enabled": "false" },
                }),
            );
        }
    }
    config
}

fn account(ctx: &RequestContext) -> String {
    match &ctx.scope {
        Scope::Aws { account, .. } => account.clone(),
        _ => "000000000000".into(),
    }
}

fn if_match(input: &OpInput) -> Option<&str> {
    input
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("if-match"))
        .map(|(_, v)| v.as_str())
}

impl CloudFront {
    fn now(&self) -> String {
        let t = self.host.clock.now();
        t.replace_nanosecond(t.millisecond() as u32 * 1_000_000)
            .unwrap_or(t)
            .format(&Rfc3339)
            .unwrap_or_default()
    }

    fn short_id(&self, prefix: &str) -> String {
        format!("{prefix}{}", self.host.ids.alnum(13).to_ascii_uppercase())
    }

    fn etag(&self) -> String {
        self.short_id("E")
    }

    fn key(ctx: &RequestContext, ty: &str, id: &str) -> String {
        format!("{}/{ty}/{id}", account(ctx))
    }

    fn arn(ctx: &RequestContext, segment: &str, id: &str) -> String {
        format!("arn:aws:cloudfront::{}:{segment}/{id}", account(ctx))
    }

    fn check_etag(rec_etag: &str, input: &OpInput) -> Result<(), CloudError> {
        match if_match(input) {
            None | Some("") => Err(err(
                400,
                "InvalidIfMatchVersion",
                "The If-Match version is missing or not valid for the resource.",
            )),
            Some(e) if e == rec_etag => Ok(()),
            Some(_) => Err(err(
                412,
                "PreconditionFailed",
                "The precondition given in one or more of the request-header fields evaluated to false.",
            )),
        }
    }

    fn record(&self, ctx: &RequestContext, kind: Kind, id: &str) -> Result<CrudRecord, CloudError> {
        self.engine
            .get(&ctx.sandbox, kind.ty, &Self::key(ctx, kind.ty, id))
            .ok_or_else(|| {
                err(
                    404,
                    kind.not_found,
                    format!("The specified {} does not exist.", kind.noun),
                )
            })
    }

    /// The stored record, or a managed policy (which has no record and never changes).
    fn body_of(&self, ctx: &RequestContext, kind: Kind, id: &str) -> Result<Value, CloudError> {
        if let Some(m) = managed::find(kind.ty, id) {
            return Ok(m);
        }
        self.record(ctx, kind, id).map(|r| r.body)
    }

    /// The resource document (`<Distribution>`, `<CachePolicy>`, …) for a stored body.
    fn entity(kind: Kind, body: &Value) -> Value {
        let mut e = Map::new();
        e.insert("Id".into(), body["Id"].clone());
        match kind.noun {
            "Distribution" => {
                for k in ["ARN", "Status", "LastModifiedTime", "DomainName"] {
                    e.insert(k.into(), body[k].clone());
                }
                e.insert("InProgressInvalidationBatches".into(), json!(0));
                let signers = json!({ "Enabled": false, "Quantity": 0 });
                e.insert("ActiveTrustedSigners".into(), signers.clone());
                e.insert("ActiveTrustedKeyGroups".into(), signers);
            }
            "CloudFrontOriginAccessIdentity" => {
                e.insert(
                    "S3CanonicalUserId".into(),
                    body["S3CanonicalUserId"].clone(),
                );
            }
            "OriginAccessControl" => {}
            "PublicKey" => {
                e.insert("CreatedTime".into(), body["LastModifiedTime"].clone());
            }
            _ => {
                e.insert("LastModifiedTime".into(), body["LastModifiedTime"].clone());
            }
        }
        e.insert(kind.config.into(), body["Config"].clone());
        Value::Object(e)
    }

    fn with_etag(out: OpOutput, etag: &str) -> OpOutput {
        out.with_header("ETag", etag)
    }

    fn create(
        &self,
        ctx: &RequestContext,
        kind: Kind,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let (config, tags) = if kind.noun == "Distribution" && input.query("WithTags").is_some() {
            let w = &input.body["DistributionConfigWithTags"];
            (w["DistributionConfig"].clone(), items(&w["Tags"], "Tag"))
        } else {
            (input.body[kind.config].clone(), vec![])
        };
        if !config.is_object() {
            return Err(err(
                400,
                "MalformedInput",
                format!("Missing {}.", kind.config),
            ));
        }
        let existing: Vec<CrudRecord> = self
            .engine
            .list(&ctx.sandbox, kind.ty, &account(ctx))
            .into_iter()
            .filter(|r| r.parent == account(ctx))
            .collect();
        if let Some(code) = kind.duplicate {
            let name = str_of(&config, "Name");
            let taken = existing
                .iter()
                .any(|r| str_of(&r.body["Config"], "Name") == name)
                || managed::by_name(kind.ty, name).is_some();
            if taken {
                return Err(err(
                    409,
                    code,
                    format!("A {} with this name already exists.", kind.noun),
                ));
            }
        }
        if let Some(caller) = config.get("CallerReference") {
            if existing
                .iter()
                .any(|r| r.body["Config"].get("CallerReference") == Some(caller))
            {
                let code = match kind.noun {
                    "Distribution" => "DistributionAlreadyExists",
                    "PublicKey" => "PublicKeyAlreadyExists",
                    _ => "CloudFrontOriginAccessIdentityAlreadyExists",
                };
                return Err(err(409, code, "The caller reference you attempted to create the resource with is associated with another resource."));
            }
        }
        if kind.noun == "PublicKey"
            && !str_of(&config, "EncodedKey").contains("-----BEGIN PUBLIC KEY-----")
        {
            return Err(err(
                400,
                "InvalidArgument",
                "EncodedKey is not a PEM public key.",
            ));
        }
        if kind.noun == "KeyGroup" {
            for k in items_of_group(&config) {
                self.record(ctx, PUBLIC_KEY, k.as_str().unwrap_or_default())?;
            }
        }
        if kind.noun == "Distribution" {
            self.check_distribution(ctx, &normalize(kind, config.clone()), None)?;
        }
        let id = match kind.noun {
            "PublicKey" => self.short_id("K"),
            "Distribution" | "CloudFrontOriginAccessIdentity" | "OriginAccessControl" => {
                self.short_id("E")
            }
            _ => self.host.ids.uuid().to_string(),
        };
        let etag = self.etag();
        let mut body = json!({
            "Id": id,
            "Config": normalize(kind, config),
            "ETag": etag,
            "LastModifiedTime": self.now(),
        });
        match kind.noun {
            "Distribution" => {
                body["ARN"] = json!(Self::arn(ctx, "distribution", &id));
                body["Status"] = json!("Deployed");
                body["DomainName"] = json!(format!(
                    "d{}.cloudfront.net",
                    self.host.ids.alnum(13).to_ascii_lowercase()
                ));
            }
            "CloudFrontOriginAccessIdentity" => {
                body["S3CanonicalUserId"] = json!(format!(
                    "{:x}{:x}",
                    self.host.ids.uuid().as_u128(),
                    self.host.ids.uuid().as_u128()
                ));
            }
            _ => {}
        }
        let t = CrudTarget {
            id: Self::key(ctx, kind.ty, &id),
            name: id.clone(),
            parent: account(ctx),
        };
        self.engine
            .create(&ctx.sandbox, kind.ty, &t, body.clone())?;
        if let Some(arn) = body.get("ARN").and_then(Value::as_str) {
            self.set_tags(ctx, arn, tags, &[])?;
        }
        Ok(
            Self::with_etag(document(201, kind.noun, &Self::entity(kind, &body)), &etag)
                .with_header("Location", format!("{API}/{}/{id}", kind.ty)),
        )
    }

    fn get(
        &self,
        ctx: &RequestContext,
        kind: Kind,
        id: &str,
        config_only: bool,
    ) -> Result<OpOutput, CloudError> {
        let body = self.body_of(ctx, kind, id)?;
        let etag = str_of(&body, "ETag").to_string();
        let out = if config_only {
            document(200, kind.config, &body["Config"])
        } else {
            document(200, kind.noun, &Self::entity(kind, &body))
        };
        Ok(Self::with_etag(out, &etag))
    }

    fn update(
        &self,
        ctx: &RequestContext,
        kind: Kind,
        id: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        if managed::find(kind.ty, id).is_some() {
            return Err(err(
                400,
                "IllegalUpdate",
                "Managed policies can't be updated.",
            ));
        }
        let rec = self.record(ctx, kind, id)?;
        Self::check_etag(str_of(&rec.body, "ETag"), input)?;
        let config = input.body[kind.config].clone();
        if !config.is_object() {
            return Err(err(
                400,
                "MalformedInput",
                format!("Missing {}.", kind.config),
            ));
        }
        if let Some(code) = kind.duplicate {
            let name = str_of(&config, "Name");
            let taken = self
                .engine
                .list(&ctx.sandbox, kind.ty, &account(ctx))
                .iter()
                .any(|r| r.id != rec.id && str_of(&r.body["Config"], "Name") == name);
            if taken {
                return Err(err(
                    409,
                    code,
                    format!("A {} with this name already exists.", kind.noun),
                ));
            }
        }
        let etag = self.etag();
        let mut body = rec.body.clone();
        if kind.noun == "Distribution" {
            self.check_distribution(ctx, &normalize(kind, config.clone()), Some(id))?;
        }
        body["Config"] = normalize(kind, config);
        body["ETag"] = json!(etag);
        body["LastModifiedTime"] = json!(self.now());
        self.engine.replace(&ctx.sandbox, rec, body.clone())?;
        Ok(Self::with_etag(
            document(200, kind.noun, &Self::entity(kind, &body)),
            &etag,
        ))
    }

    fn delete(
        &self,
        ctx: &RequestContext,
        kind: Kind,
        id: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        if managed::find(kind.ty, id).is_some() {
            return Err(err(
                400,
                "IllegalDelete",
                "Managed policies can't be deleted.",
            ));
        }
        let rec = self.record(ctx, kind, id)?;
        Self::check_etag(str_of(&rec.body, "ETag"), input)?;
        if kind.noun == "Distribution" && rec.body["Config"]["Enabled"] != json!("false") {
            return Err(err(
                409,
                "DistributionNotDisabled",
                "The distribution you are trying to delete has not been disabled.",
            ));
        }
        if let Some((code, used)) = self.in_use(ctx, kind, id) {
            if used {
                return Err(err(
                    409,
                    code,
                    format!("The {} is in use by a distribution.", kind.noun),
                ));
            }
        }
        self.engine.delete(&ctx.sandbox, kind.ty, &rec.id);
        if let Some(arn) = rec.body.get("ARN").and_then(Value::as_str) {
            self.engine.delete(&ctx.sandbox, TAGS, arn);
        }
        Ok(OpOutput::empty(204))
    }

    /// Whether a distribution's config references policy or access control `id`.
    fn in_use(&self, ctx: &RequestContext, kind: Kind, id: &str) -> Option<(&'static str, bool)> {
        let code = match kind.noun {
            "CachePolicy" => "CachePolicyInUse",
            "OriginRequestPolicy" => "OriginRequestPolicyInUse",
            "ResponseHeadersPolicy" => "ResponseHeadersPolicyInUse",
            "OriginAccessControl" => "OriginAccessControlInUse",
            "CloudFrontOriginAccessIdentity" => "CloudFrontOriginAccessIdentityInUse",
            "KeyGroup" => "ResourceInUse",
            "PublicKey" => {
                let used = self
                    .engine
                    .list(&ctx.sandbox, KEY_GROUP.ty, &account(ctx))
                    .iter()
                    .any(|g| items_of_group(&g.body["Config"]).iter().any(|k| k == id));
                return Some(("PublicKeyInUse", used));
            }
            _ => return None,
        };
        let used = self
            .engine
            .list(&ctx.sandbox, DISTRIBUTION.ty, &account(ctx))
            .iter()
            .any(|d| {
                d.body["Config"].to_string().contains(&format!("\"{id}\""))
                    || d.body["Config"].to_string().contains(&format!("/{id}\""))
            });
        Some((code, used))
    }

    fn list(
        &self,
        ctx: &RequestContext,
        kind: Kind,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let ty_filter = input.query("Type");
        let mut summaries: Vec<Value> = Vec::new();
        if ty_filter.is_none_or(|t| t == "managed") {
            for m in managed::all(kind.ty) {
                summaries.push(json!({ "Type": "managed", kind.noun: Self::entity(kind, &m) }));
            }
        }
        let mut recs: Vec<CrudRecord> = self
            .engine
            .list(&ctx.sandbox, kind.ty, &account(ctx))
            .into_iter()
            .filter(|r| r.parent == account(ctx))
            .collect();
        recs.sort_by_key(|r| r.created);
        for r in recs {
            let b = &r.body;
            let c = &b["Config"];
            let s = match kind.noun {
                "Distribution" => {
                    let mut s = Map::new();
                    for k in [
                        "Id",
                        "ARN",
                        "ETag",
                        "Status",
                        "LastModifiedTime",
                        "DomainName",
                    ] {
                        s.insert(k.into(), b[k].clone());
                    }
                    for k in [
                        "Aliases",
                        "Origins",
                        "OriginGroups",
                        "DefaultCacheBehavior",
                        "CacheBehaviors",
                        "CustomErrorResponses",
                        "Comment",
                        "PriceClass",
                        "Enabled",
                        "ViewerCertificate",
                        "Restrictions",
                        "WebACLId",
                        "HttpVersion",
                        "IsIPV6Enabled",
                        "Staging",
                    ] {
                        if let Some(v) = c.get(k) {
                            s.insert(k.into(), v.clone());
                        }
                    }
                    s.entry("Staging").or_insert(json!("false"));
                    Value::Object(s)
                }
                "CloudFrontOriginAccessIdentity" => json!({
                    "Id": b["Id"], "S3CanonicalUserId": b["S3CanonicalUserId"], "Comment": c["Comment"],
                }),
                "PublicKey" => {
                    let mut s = c.as_object().cloned().unwrap_or_default();
                    s.remove("CallerReference");
                    s.insert("Id".into(), b["Id"].clone());
                    s.insert("CreatedTime".into(), b["LastModifiedTime"].clone());
                    Value::Object(s)
                }
                "KeyGroup" => json!({ "KeyGroup": Self::entity(kind, b) }),
                "OriginAccessControl" => {
                    let mut s = c.as_object().cloned().unwrap_or_default();
                    s.insert("Id".into(), b["Id"].clone());
                    Value::Object(s)
                }
                _ if ty_filter == Some("managed") => continue,
                _ => json!({ "Type": "custom", kind.noun: Self::entity(kind, b) }),
            };
            summaries.push(s);
        }
        let mut list = quantity_list(kind.summary, summaries);
        list["MaxItems"] = json!(100);
        if matches!(
            kind.noun,
            "Distribution" | "CloudFrontOriginAccessIdentity" | "OriginAccessControl"
        ) {
            list["Marker"] = json!("");
            list["IsTruncated"] = json!(false);
        }
        Ok(document(200, kind.list_root, &list))
    }

    fn tags_of(&self, ctx: &RequestContext, arn: &str) -> Vec<Value> {
        self.engine
            .get(&ctx.sandbox, TAGS, arn)
            .and_then(|r| r.body["Tags"].as_array().cloned())
            .unwrap_or_default()
    }

    fn set_tags(
        &self,
        ctx: &RequestContext,
        arn: &str,
        add: Vec<Value>,
        remove: &[Value],
    ) -> Result<(), CloudError> {
        let mut tags = self.tags_of(ctx, arn);
        for t in add {
            tags.retain(|x| x["Key"] != t["Key"]);
            tags.push(t);
        }
        tags.retain(|x| !remove.contains(&x["Key"]));
        let body = json!({ "Tags": tags });
        match self.engine.get(&ctx.sandbox, TAGS, arn) {
            Some(r) => {
                self.engine.replace(&ctx.sandbox, r, body)?;
            }
            None => {
                let t = CrudTarget {
                    id: arn.to_string(),
                    name: arn.to_string(),
                    parent: String::new(),
                };
                self.engine.create(&ctx.sandbox, TAGS, &t, body)?;
            }
        }
        Ok(())
    }

    fn tagging(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        list: bool,
    ) -> Result<OpOutput, CloudError> {
        let arn = input.query("Resource").unwrap_or_default().to_string();
        let exists = arn
            .rsplit_once('/')
            .map(|(_, id)| {
                self.record(ctx, DISTRIBUTION, id).is_ok()
                    || self
                        .engine
                        .get(&ctx.sandbox, FUNCTION, &Self::key(ctx, FUNCTION, id))
                        .is_some()
                    || self
                        .engine
                        .list(&ctx.sandbox, KVS, &account(ctx))
                        .iter()
                        .any(|r| r.body["Id"] == id)
            })
            .unwrap_or(false);
        if !exists || mcle_cloud_aws::foreign_arn(&ctx.scope, &arn) {
            return Err(err(
                404,
                "NoSuchResource",
                "The specified CloudFront resource does not exist.",
            ));
        }
        if list {
            let tags = self.tags_of(ctx, &arn);
            return Ok(document(
                200,
                "Tags",
                &json!({ "Items": if tags.is_empty() { json!("") } else { json!({ "Tag": tags }) } }),
            ));
        }
        match input.query("Operation") {
            Some("Untag") => {
                let keys: Vec<Value> = match input.body["TagKeys"]
                    .get("Items")
                    .and_then(|i| i.get("Key"))
                {
                    Some(Value::Array(a)) => a.clone(),
                    Some(v) => vec![v.clone()],
                    None => vec![],
                };
                self.set_tags(ctx, &arn, vec![], &keys)?;
            }
            _ => self.set_tags(ctx, &arn, items(&input.body["Tags"], "Tag"), &[])?,
        }
        Ok(OpOutput::empty(204))
    }

    fn function_record(&self, ctx: &RequestContext, name: &str) -> Result<CrudRecord, CloudError> {
        self.engine
            .get(&ctx.sandbox, FUNCTION, &Self::key(ctx, FUNCTION, name))
            .ok_or_else(|| err(404, "NoSuchFunctionExists", "The function does not exist."))
    }

    /// One stage of a function (`DEVELOPMENT` or `LIVE`) as `{Config, Code, ETag, …}`.
    fn stage<'a>(rec: &'a CrudRecord, stage: &str) -> Result<&'a Value, CloudError> {
        let s = if stage == "LIVE" {
            &rec.body["Live"]
        } else {
            &rec.body["Development"]
        };
        if s.is_object() {
            Ok(s)
        } else {
            Err(err(
                404,
                "NoSuchFunctionExists",
                "The function does not exist.",
            ))
        }
    }

    fn function_summary(
        ctx: &RequestContext,
        rec: &CrudRecord,
        stage: &str,
    ) -> Result<Value, CloudError> {
        let s = Self::stage(rec, stage)?;
        let status = if stage == "LIVE"
            || rec.body["Live"]["Code"] == s["Code"] && rec.body["Live"]["Config"] == s["Config"]
        {
            "UNASSOCIATED"
        } else {
            "UNPUBLISHED"
        };
        Ok(json!({
            "Name": rec.body["Name"],
            "Status": status,
            "FunctionConfig": s["Config"],
            "FunctionMetadata": {
                "FunctionARN": Self::arn(ctx, "function", str_of(&rec.body, "Name")),
                "Stage": stage,
                "CreatedTime": rec.body["CreatedTime"],
                "LastModifiedTime": s["LastModifiedTime"],
            },
        }))
    }

    fn kvs_view(rec: &CrudRecord) -> Value {
        let b = &rec.body;
        json!({
            "Name": b["Name"], "Id": b["Id"], "Comment": b["Comment"], "ARN": b["ARN"],
            "Status": "READY", "LastModifiedTime": b["LastModifiedTime"],
        })
    }

    /// Key value stores (the container only; keys live in the separate data-plane API).
    fn key_value_stores(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
        imported: Option<Map<String, Value>>,
    ) -> Result<OpOutput, CloudError> {
        let missing = || {
            err(
                404,
                "EntityNotFound",
                "The key value store entity was not found.",
            )
        };
        match op {
            "CreateKeyValueStore" => {
                let req = &input.body["CreateKeyValueStoreRequest"];
                let req = if req.is_object() { req } else { &input.body };
                let name = str_of(req, "Name").to_string();
                let key = Self::key(ctx, KVS, &name);
                if self.engine.get(&ctx.sandbox, KVS, &key).is_some() {
                    return Err(err(
                        409,
                        "EntityAlreadyExists",
                        "The key value store entity already exists.",
                    ));
                }
                let id = self.host.ids.uuid().to_string();
                let etag = self.etag();
                let body = json!({
                    "Name": name, "Id": id, "Comment": str_of(req, "Comment"),
                    "ARN": Self::arn(ctx, KVS, &id), "LastModifiedTime": self.now(), "ETag": etag,
                });
                let t = CrudTarget {
                    id: key,
                    name: name.clone(),
                    parent: account(ctx),
                };
                let rec = self
                    .engine
                    .create(&ctx.sandbox, KVS, &t, body)?
                    .ok_or_else(|| err(409, "EntityAlreadyExists", "exists"))?;
                if let Some(items) = imported {
                    let key = format!("{}/{id}", account(ctx));
                    let t = CrudTarget {
                        id: key.clone(),
                        name: key,
                        parent: account(ctx),
                    };
                    let data = json!({
                        "ETag": self.host.ids.uuid().simple().to_string(),
                        "Items": items,
                        "LastModified": self.host.clock.now().unix_timestamp(),
                    });
                    self.engine.create(&ctx.sandbox, jsfn::KVS_DATA, &t, data)?;
                }
                Ok(
                    Self::with_etag(document(201, "KeyValueStore", &Self::kvs_view(&rec)), &etag)
                        .with_header(
                            "Location",
                            format!("{API}/{KVS}/{}", Self::arn(ctx, KVS, &id)),
                        ),
                )
            }
            "ListKeyValueStores" => {
                let all: Vec<Value> = self
                    .engine
                    .list(&ctx.sandbox, KVS, &account(ctx))
                    .iter()
                    .map(Self::kvs_view)
                    .collect();
                let mut list = quantity_list("KeyValueStore", all);
                list["MaxItems"] = json!(100);
                Ok(document(200, "KeyValueStoreList", &list))
            }
            _ => {
                let name = input.param("Name").unwrap_or_default();
                let rec = self
                    .engine
                    .get(&ctx.sandbox, KVS, &Self::key(ctx, KVS, name))
                    .ok_or_else(missing)?;
                let etag = str_of(&rec.body, "ETag").to_string();
                match op {
                    "DescribeKeyValueStore" => Ok(Self::with_etag(
                        document(200, "KeyValueStore", &Self::kvs_view(&rec)),
                        &etag,
                    )),
                    "UpdateKeyValueStore" => {
                        Self::check_etag(&etag, input)?;
                        let req = &input.body["UpdateKeyValueStoreRequest"];
                        let req = if req.is_object() { req } else { &input.body };
                        let mut body = rec.body.clone();
                        body["Comment"] = json!(str_of(req, "Comment"));
                        body["LastModifiedTime"] = json!(self.now());
                        let etag = self.etag();
                        body["ETag"] = json!(etag);
                        let rec = self.engine.replace(&ctx.sandbox, rec, body)?;
                        Ok(Self::with_etag(
                            document(200, "KeyValueStore", &Self::kvs_view(&rec)),
                            &etag,
                        ))
                    }
                    _ => {
                        Self::check_etag(&etag, input)?;
                        if self.store_in_use(ctx, str_of(&rec.body, "ARN")) {
                            return Err(err(
                                409,
                                "CannotDeleteEntityWhileInUse",
                                "The key value store is associated with a function.",
                            ));
                        }
                        let data = format!("{}/{}", account(ctx), str_of(&rec.body, "Id"));
                        self.engine.delete(&ctx.sandbox, jsfn::KVS_DATA, &data);
                        self.engine.delete(&ctx.sandbox, KVS, &rec.id);
                        Ok(OpOutput::empty(204))
                    }
                }
            }
        }
    }

    fn store_in_use(&self, ctx: &RequestContext, arn: &str) -> bool {
        self.engine
            .list(&ctx.sandbox, FUNCTION, &account(ctx))
            .iter()
            .any(|f| {
                ["Development", "Live"].iter().any(|stage| {
                    testfn::associated_store(&f.body[*stage]["Config"]).as_deref() == Some(arn)
                })
            })
    }

    /// The keys an `ImportSource` holds, read from S3 as the caller.
    async fn imported(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Option<Map<String, Value>>, CloudError> {
        let req = &input.body["CreateKeyValueStoreRequest"];
        let source = &req["ImportSource"];
        if source.is_null() {
            return Ok(None);
        }
        let bad = |why: &str| err(400, "InvalidArgument", format!("ImportSource: {why}"));
        let arn = str_of(source, "SourceARN");
        let (bucket, key) = arn
            .strip_prefix("arn:aws:s3:::")
            .and_then(|p| p.split_once('/'))
            .filter(|_| str_of(source, "SourceType") == "S3")
            .ok_or_else(|| bad("the source must be an S3 object ARN"))?;
        let mut call = targets::Call::new("s3", "GetObject", Value::Null);
        call.path.push(("Bucket".into(), bucket.into()));
        call.path.push(("Key".into(), key.into()));
        let who = targets::As {
            sandbox: &ctx.sandbox,
            principal: ctx.principal.clone(),
            origin: targets::resource_id(arn),
            depth: 1,
        };
        let out = targets::invoke(&self.host, who, arn, call)
            .await
            .map_err(|_| bad("the object could not be read"))?;
        let doc: Value = serde_json::from_slice(&targets::response_bytes(&out))
            .map_err(|_| bad("the object is not JSON"))?;
        let list = doc["data"]
            .as_array()
            .ok_or_else(|| bad("the object needs a \"data\" list"))?;
        let mut items = Map::new();
        for entry in list {
            let (k, v) = (str_of(entry, "key"), str_of(entry, "value"));
            if k.is_empty() || k.len() > 512 || v.is_empty() || v.len() > 1024 {
                return Err(bad("keys are 1 to 512 bytes and values 1 to 1024 bytes"));
            }
            if items.insert(k.to_string(), json!(v)).is_some() {
                return Err(bad("a key appears twice"));
            }
        }
        Ok(Some(items))
    }

    fn functions(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let stage = input.query("Stage").unwrap_or("DEVELOPMENT");
        match op {
            "CreateFunction" => {
                let req = &input.body["CreateFunctionRequest"];
                let name = str_of(req, "Name").to_string();
                if self
                    .engine
                    .get(&ctx.sandbox, FUNCTION, &Self::key(ctx, FUNCTION, &name))
                    .is_some()
                {
                    return Err(err(
                        409,
                        "FunctionAlreadyExists",
                        "A function with the same name already exists in this AWS account.",
                    ));
                }
                self.check_function(ctx, &req["FunctionConfig"], &req["FunctionCode"])?;
                let etag = self.etag();
                let now = self.now();
                let body = json!({
                    "Name": name,
                    "CreatedTime": now,
                    "Development": { "Config": req["FunctionConfig"], "Code": req["FunctionCode"], "ETag": etag, "LastModifiedTime": now },
                    "Live": null,
                });
                let t = CrudTarget {
                    id: Self::key(ctx, FUNCTION, &name),
                    name: name.clone(),
                    parent: account(ctx),
                };
                let rec = self
                    .engine
                    .create(&ctx.sandbox, FUNCTION, &t, body)?
                    .ok_or_else(|| err(409, "FunctionAlreadyExists", "exists"))?;
                Ok(Self::with_etag(
                    document(
                        201,
                        "FunctionSummary",
                        &Self::function_summary(ctx, &rec, "DEVELOPMENT")?,
                    ),
                    &etag,
                )
                .with_header(
                    "Location",
                    format!("{API}/function/{}", Self::arn(ctx, "function", &name)),
                ))
            }
            "ListFunctions" => {
                let stage = input.query("Stage");
                let mut out = Vec::new();
                for r in self.engine.list(&ctx.sandbox, FUNCTION, &account(ctx)) {
                    for s in ["DEVELOPMENT", "LIVE"] {
                        if stage.is_none_or(|x| x == s) {
                            if let Ok(v) = Self::function_summary(ctx, &r, s) {
                                out.push(v);
                            }
                        }
                    }
                }
                let mut list = quantity_list("FunctionSummary", out);
                list["MaxItems"] = json!(100);
                Ok(document(200, "FunctionList", &list))
            }
            _ => {
                let name = input.param("Name").unwrap_or_default().to_string();
                let rec = self.function_record(ctx, &name)?;
                match op {
                    "DescribeFunction" => {
                        let etag = str_of(Self::stage(&rec, stage)?, "ETag").to_string();
                        Ok(Self::with_etag(
                            document(
                                200,
                                "FunctionSummary",
                                &Self::function_summary(ctx, &rec, stage)?,
                            ),
                            &etag,
                        ))
                    }
                    "GetFunction" => {
                        let s = Self::stage(&rec, stage)?;
                        let code = base64::engine::general_purpose::STANDARD
                            .decode(str_of(s, "Code"))
                            .unwrap_or_default();
                        let mut out = OpOutput::empty(200);
                        out.body = Body::Bytes {
                            content_type: "application/octet-stream".into(),
                            data: code.into(),
                        };
                        Ok(Self::with_etag(out, str_of(s, "ETag")))
                    }
                    "UpdateFunction" => {
                        Self::check_etag(str_of(&rec.body["Development"], "ETag"), input)?;
                        let req = &input.body["UpdateFunctionRequest"];
                        self.check_function(ctx, &req["FunctionConfig"], &req["FunctionCode"])?;
                        let etag = self.etag();
                        let mut body = rec.body.clone();
                        body["Development"] = json!({ "Config": req["FunctionConfig"], "Code": req["FunctionCode"], "ETag": etag, "LastModifiedTime": self.now() });
                        let rec = self.engine.replace(&ctx.sandbox, rec, body)?;
                        // The UpdateFunction output model names its ETag header `ETtag`.
                        Ok(Self::with_etag(
                            document(
                                200,
                                "FunctionSummary",
                                &Self::function_summary(ctx, &rec, "DEVELOPMENT")?,
                            ),
                            &etag,
                        )
                        .with_header("ETtag", &etag))
                    }
                    "PublishFunction" => {
                        Self::check_etag(str_of(&rec.body["Development"], "ETag"), input)?;
                        let mut body = rec.body.clone();
                        let mut live = rec.body["Development"].clone();
                        live["ETag"] = json!(self.etag());
                        live["LastModifiedTime"] = json!(self.now());
                        body["Live"] = live;
                        let rec = self.engine.replace(&ctx.sandbox, rec, body)?;
                        Ok(document(
                            200,
                            "FunctionSummary",
                            &Self::function_summary(ctx, &rec, "LIVE")?,
                        ))
                    }
                    "DeleteFunction" => {
                        Self::check_etag(str_of(&rec.body["Development"], "ETag"), input)?;
                        let arn = Self::arn(ctx, "function", &name);
                        if self
                            .engine
                            .list(&ctx.sandbox, DISTRIBUTION.ty, &account(ctx))
                            .iter()
                            .any(|d| d.body["Config"].to_string().contains(&format!("\"{arn}\"")))
                        {
                            return Err(err(
                                409,
                                "FunctionInUse",
                                "Cannot delete function, it's in use by a distribution.",
                            ));
                        }
                        self.engine.delete(&ctx.sandbox, FUNCTION, &rec.id);
                        Ok(OpOutput::empty(204))
                    }
                    _ => Err(CloudError::not_implemented("cloudfront", op)),
                }
            }
        }
    }

    fn invalidations(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let dist = input
            .param("DistributionId")
            .unwrap_or_default()
            .to_string();
        self.record(ctx, DISTRIBUTION, &dist)?;
        let parent = Self::key(ctx, INVALIDATION, &dist);
        match op {
            "CreateInvalidation" => {
                let id = self.short_id("I");
                let body = json!({
                    "Id": id,
                    "Status": "Completed",
                    "CreateTime": self.now(),
                    "InvalidationBatch": input.body["InvalidationBatch"],
                });
                let t = CrudTarget {
                    id: format!("{parent}/{id}"),
                    name: id.clone(),
                    parent: parent.clone(),
                };
                self.engine
                    .create(&ctx.sandbox, INVALIDATION, &t, body.clone())?;
                let paths =
                    edge::config::strings(&input.body["InvalidationBatch"], "Paths", "Path");
                edge::invalidate(&self.host, &ctx.sandbox, &dist, &paths);
                Ok(document(201, "Invalidation", &body).with_header(
                    "Location",
                    format!("{API}/distribution/{dist}/invalidation/{id}"),
                ))
            }
            "GetInvalidation" => {
                let id = input.param("Id").unwrap_or_default();
                let rec = self
                    .engine
                    .get(&ctx.sandbox, INVALIDATION, &format!("{parent}/{id}"))
                    .ok_or_else(|| {
                        err(
                            404,
                            "NoSuchInvalidation",
                            "The specified invalidation does not exist.",
                        )
                    })?;
                Ok(document(200, "Invalidation", &rec.body))
            }
            _ => {
                let mut recs = self.engine.list(&ctx.sandbox, INVALIDATION, &parent);
                recs.sort_by_key(|r| std::cmp::Reverse(r.created));
                let items: Vec<Value> = recs
                    .iter()
                    .map(|r| json!({ "Id": r.body["Id"], "CreateTime": r.body["CreateTime"], "Status": r.body["Status"] }))
                    .collect();
                let mut list = quantity_list("InvalidationSummary", items);
                list["Marker"] = json!("");
                list["MaxItems"] = json!(100);
                list["IsTruncated"] = json!(false);
                Ok(document(200, "InvalidationList", &list))
            }
        }
    }
}

/// The public key ids of a key group's config.
fn items_of_group(config: &Value) -> Vec<Value> {
    match config["Items"].get("PublicKey") {
        Some(Value::Array(a)) => a.clone(),
        Some(v @ Value::String(_)) => vec![v.clone()],
        _ => vec![],
    }
}

impl CloudFront {
    fn monitoring(
        &self,
        ctx: &RequestContext,
        name: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        const TY: &str = "monitoring-subscription";
        let id = input.param("DistributionId").unwrap_or_default();
        self.record(ctx, DISTRIBUTION, id)?;
        let key = Self::key(ctx, TY, id);
        let existing = self.engine.get(&ctx.sandbox, TY, &key);
        let missing = || {
            err(
                404,
                "NoSuchMonitoringSubscription",
                "A monitoring subscription does not exist for the specified distribution.",
            )
        };
        match name {
            "CreateMonitoringSubscription" => {
                let body = input.body["MonitoringSubscription"].clone();
                if existing.is_some() {
                    return Err(err(
                        409,
                        "MonitoringSubscriptionAlreadyExists",
                        "A monitoring subscription already exists for the specified distribution.",
                    ));
                }
                let t = CrudTarget {
                    id: key,
                    name: id.to_string(),
                    parent: account(ctx),
                };
                self.engine.create(&ctx.sandbox, TY, &t, body.clone())?;
                Ok(document(200, "MonitoringSubscription", &body))
            }
            "GetMonitoringSubscription" => {
                let found = existing.ok_or_else(missing)?;
                Ok(document(200, "MonitoringSubscription", &found.body))
            }
            _ => {
                existing.ok_or_else(missing)?;
                self.engine.delete(&ctx.sandbox, TY, &key);
                Ok(OpOutput::empty(200))
            }
        }
    }

    fn distributions_by(
        &self,
        ctx: &RequestContext,
        name: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let param = |k: &str| input.param(k).unwrap_or_default().to_string();
        let wanted = match name {
            "ListDistributionsByCachePolicyId" => param("CachePolicyId"),
            "ListDistributionsByOriginRequestPolicyId" => param("OriginRequestPolicyId"),
            "ListDistributionsByResponseHeadersPolicyId" => param("ResponseHeadersPolicyId"),
            "ListDistributionsByKeyGroup" => param("KeyGroupId"),
            _ => return Err(CloudError::not_implemented("cloudfront", name)),
        };
        let quoted = format!("\"{wanted}\"");
        let found: Vec<Value> = self
            .engine
            .list(&ctx.sandbox, DISTRIBUTION.ty, &account(ctx))
            .into_iter()
            .filter(|d| d.body["Config"].to_string().contains(&quoted))
            .map(|d| d.body["Id"].clone())
            .collect();
        let mut list = quantity_list("DistributionId", found);
        list["Marker"] = json!("");
        list["MaxItems"] = json!(100);
        list["IsTruncated"] = json!(false);
        Ok(document(200, "DistributionIdList", &list))
    }
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for CloudFront {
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
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        let name = meta.name;
        // These wait on other work, so they take no turn.
        if name.starts_with("Viewer") {
            return self.serve(ctx, input).await;
        }
        if name == "TestFunction" {
            return self.test_function(ctx, &input).await;
        }
        let imported = match name {
            "CreateKeyValueStore" => self.imported(ctx, &input).await?,
            _ => None,
        };
        let _turn = TURN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match name {
            "ListTagsForResource" => return self.tagging(ctx, &input, true),
            "TagResource" | "UntagResource" => return self.tagging(ctx, &input, false),
            "CreateInvalidation" | "GetInvalidation" | "ListInvalidations" => {
                return self.invalidations(ctx, name, &input)
            }
            "CreateFunction" | "DescribeFunction" | "GetFunction" | "UpdateFunction"
            | "PublishFunction" | "DeleteFunction" | "ListFunctions" => {
                return self.functions(ctx, name, &input)
            }
            "CreateKeyValueStore"
            | "DescribeKeyValueStore"
            | "UpdateKeyValueStore"
            | "DeleteKeyValueStore"
            | "ListKeyValueStores" => return self.key_value_stores(ctx, name, &input, imported),
            "CreateDistributionWithTags" => return self.create(ctx, DISTRIBUTION, &input),
            "CreateMonitoringSubscription"
            | "GetMonitoringSubscription"
            | "DeleteMonitoringSubscription" => return self.monitoring(ctx, name, &input),
            n if n.starts_with("ListDistributionsBy") => {
                return self.distributions_by(ctx, n, &input)
            }
            _ => {}
        }
        let id = input.param("Id").unwrap_or_default().to_string();
        for kind in KINDS {
            let n = kind.noun;
            if name == format!("Create{n}") {
                return self.create(ctx, kind, &input);
            }
            if name == format!("Get{n}") {
                return self.get(ctx, kind, &id, false);
            }
            if name == format!("Get{n}Config") {
                return self.get(ctx, kind, &id, true);
            }
            if name == format!("Update{n}") {
                return self.update(ctx, kind, &id, &input);
            }
            if name == format!("Delete{n}") {
                return self.delete(ctx, kind, &id, &input);
            }
            if name == format!("List{}", kind.plural) {
                return self.list(ctx, kind, &input);
            }
        }
        Err(CloudError::not_implemented("cloudfront", name))
    }
}
