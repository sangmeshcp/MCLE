//! Custom domain names, base path mappings and VPC links. These are records: MCLE's gateway
//! serves APIs on their execute-api hosts only.

use crate::{bad_request, conflict, items, not_found, patch, scope, ApiGateway};
use mcle_cloud_aws::apigw::NS;
use mcle_cloud_aws::apigw_domains::{
    DOMAINS_NS, EDGE_ZONE, REGIONAL_ZONE, ROOT_MAPPING, VPC_LINKS_NS,
};
use mcle_sdk::{CloudError, OpInput, OpOutput, RequestContext};
use patch::{members, Kind};
use serde_json::{json, Map, Value};

/// A domain record as `GetDomainName` shows it.
fn view(ctx: &RequestContext, d: &Value) -> Value {
    let (_, region) = scope(ctx);
    let name = d["domainName"].as_str().unwrap_or_default();
    let kind = d["endpointType"].as_str().unwrap_or("EDGE");
    let target = d["targetId"].as_str().unwrap_or_default();
    let mut out = json!({
        "domainName": name,
        "domainNameArn": format!("arn:aws:apigateway:{region}::/domainnames/{name}"),
        "domainNameStatus": "AVAILABLE",
        "endpointConfiguration": {"types": [kind], "ipAddressType": "ipv4"},
        "securityPolicy": d["securityPolicy"],
        "certificateUploadDate": d["createdDate"],
        "tags": d["tags"],
    });
    if kind == "REGIONAL" {
        out["regionalCertificateArn"] = d["certificateArn"].clone();
        out["regionalDomainName"] = json!(format!("d-{target}.execute-api.{region}.amazonaws.com"));
        out["regionalHostedZoneId"] = json!(REGIONAL_ZONE);
    } else {
        out["certificateArn"] = d["certificateArn"].clone();
        out["distributionDomainName"] = json!(format!("d{target}.cloudfront.net"));
        out["distributionHostedZoneId"] = json!(EDGE_ZONE);
    }
    out
}

fn mapping_view(path: &str, m: &Value) -> Value {
    json!({"basePath": path, "restApiId": m["apiId"], "stage": m["stage"]})
}

/// Whether any custom domain maps to the API.
pub fn mapped(gateway: &ApiGateway, ctx: &RequestContext, api_id: &str) -> bool {
    let (account, region) = scope(ctx);
    let prefix = format!("{account}/{region}/");
    gateway
        .host
        .state
        .list(DOMAINS_NS, &ctx.sandbox, &prefix)
        .iter()
        .any(|(_, d)| {
            d["mappings"]
                .as_object()
                .is_some_and(|m| m.values().any(|m| m["apiId"] == api_id))
        })
}

impl ApiGateway {
    fn domain_key(ctx: &RequestContext, name: &str) -> String {
        let (account, region) = scope(ctx);
        format!("{account}/{region}/{}", name.to_ascii_lowercase())
    }

    fn domain(&self, ctx: &RequestContext, name: &str) -> Result<Value, CloudError> {
        self.host
            .state
            .get(DOMAINS_NS, &ctx.sandbox, &Self::domain_key(ctx, name))
            .ok_or_else(|| not_found("domain name", name))
    }

    fn save_domain(&self, ctx: &RequestContext, d: &Value) {
        let name = d["domainName"].as_str().unwrap_or_default();
        self.host.state.put(
            DOMAINS_NS,
            &ctx.sandbox,
            &Self::domain_key(ctx, name),
            d.clone(),
        );
    }

    pub(crate) fn domain_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let name = input.param("domainName").unwrap_or_default().to_string();
        let (account, region) = scope(ctx);
        Ok(match op {
            "CreateDomainName" => {
                let b = members(&input.body);
                if let Some(k) = [
                    "certificateBody",
                    "certificatePrivateKey",
                    "certificateChain",
                    "mutualTlsAuthentication",
                    "policy",
                    "ownershipVerificationCertificateArn",
                    "routingMode",
                    "endpointAccessMode",
                ]
                .iter()
                .find(|k| b.contains_key(**k))
                {
                    return Err(bad_request(format!("MCLE does not support {k}")));
                }
                let text = |k: &str| b.get(k).and_then(Value::as_str);
                let name = text("domainName")
                    .filter(|n| n.contains('.'))
                    .ok_or_else(|| bad_request("A domain name is required"))?;
                if self.domain(ctx, name).is_ok() {
                    return Err(conflict("The domain name you provided already exists."));
                }
                let kind = b
                    .get("endpointConfiguration")
                    .and_then(|e| e["types"][0].as_str())
                    .unwrap_or("EDGE");
                if !matches!(kind, "EDGE" | "REGIONAL") {
                    return Err(bad_request("MCLE does not support private domain names"));
                }
                let certificate = if kind == "REGIONAL" {
                    text("regionalCertificateArn")
                } else {
                    text("certificateArn")
                };
                let certificate = certificate.ok_or_else(|| {
                    bad_request("A certificate ARN for the endpoint type is required")
                })?;
                let d = json!({
                    "domainName": name,
                    "certificateArn": certificate,
                    "endpointType": kind,
                    "securityPolicy": text("securityPolicy").unwrap_or("TLS_1_2"),
                    "createdDate": self.now(),
                    "targetId": self.id(12),
                    "tags": b.get("tags").cloned().unwrap_or_else(|| json!({})),
                    "mappings": {},
                });
                self.save_domain(ctx, &d);
                OpOutput::json_status(201, view(ctx, &d))
            }
            "GetDomainName" => OpOutput::json(view(ctx, &self.domain(ctx, &name)?)),
            "GetDomainNames" => items(
                self.host
                    .state
                    .list(DOMAINS_NS, &ctx.sandbox, &format!("{account}/{region}/"))
                    .iter()
                    .map(|(_, d)| view(ctx, d))
                    .collect(),
            ),
            "UpdateDomainName" => {
                let mut d = self.domain(ctx, &name)?;
                let mut patched = d.clone();
                patch::apply(
                    &mut patched,
                    &input.body,
                    &[
                        ("certificateArn", "certificateArn", Kind::Text),
                        ("regionalCertificateArn", "certificateArn", Kind::Text),
                        ("securityPolicy", "securityPolicy", Kind::Text),
                    ],
                )?;
                d = patched;
                self.save_domain(ctx, &d);
                OpOutput::json(view(ctx, &d))
            }
            _ => {
                self.domain(ctx, &name)?;
                self.host
                    .state
                    .delete(DOMAINS_NS, &ctx.sandbox, &Self::domain_key(ctx, &name));
                OpOutput::empty(202)
            }
        })
    }

    /// The API and stage a mapping names must exist.
    fn check_target(&self, ctx: &RequestContext, m: &Value) -> Result<(), CloudError> {
        let (account, region) = scope(ctx);
        let api = m["apiId"].as_str().unwrap_or_default();
        let doc = self
            .host
            .state
            .get(NS, &ctx.sandbox, &format!("{account}/{region}/{api}"))
            .ok_or_else(|| bad_request("Invalid REST API identifier specified"))?;
        match m["stage"].as_str().filter(|s| !s.is_empty()) {
            Some(stage) if doc["stages"].get(stage).is_none() => {
                Err(bad_request("Invalid stage identifier specified"))
            }
            _ => Ok(()),
        }
    }

    pub(crate) fn mapping_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let mut d = self.domain(ctx, input.param("domainName").unwrap_or_default())?;
        let path = input.param("basePath").unwrap_or_default().to_string();
        let clean = |p: &str| match p.trim_matches('/') {
            "" => ROOT_MAPPING.to_string(),
            p => p.to_string(),
        };
        let taken = || conflict("Base path already exists for this domain name");
        Ok(match op {
            "CreateBasePathMapping" => {
                let b = members(&input.body);
                let text = |k: &str| b.get(k).and_then(Value::as_str);
                let path = clean(text("basePath").unwrap_or_default());
                if d["mappings"].get(&path).is_some() {
                    return Err(taken());
                }
                let mapping =
                    json!({"apiId": text("restApiId"), "stage": text("stage"), "id": self.id(6)});
                self.check_target(ctx, &mapping)?;
                d["mappings"][&path] = mapping.clone();
                self.save_domain(ctx, &d);
                OpOutput::json_status(201, mapping_view(&path, &mapping))
            }
            "GetBasePathMappings" => items(
                d["mappings"]
                    .as_object()
                    .into_iter()
                    .flatten()
                    .map(|(p, m)| mapping_view(p, m))
                    .collect(),
            ),
            _ => {
                let mut m = d["mappings"]
                    .get(&path)
                    .cloned()
                    .ok_or_else(|| not_found("base path mapping", &path))?;
                match op {
                    "GetBasePathMapping" => OpOutput::json(mapping_view(&path, &m)),
                    "UpdateBasePathMapping" => {
                        let mut patched = m.clone();
                        patched["basePath"] = json!(path);
                        patch::apply(
                            &mut patched,
                            &input.body,
                            &[
                                ("basePath", "basePath", Kind::Text),
                                ("basepath", "basePath", Kind::Text),
                                ("restapiId", "apiId", Kind::Text),
                                ("restApiId", "apiId", Kind::Text),
                                ("stage", "stage", Kind::Text),
                            ],
                        )?;
                        let to = clean(patched["basePath"].as_str().unwrap_or_default());
                        if to != path && d["mappings"].get(&to).is_some() {
                            return Err(taken());
                        }
                        if let Some(o) = patched.as_object_mut() {
                            o.remove("basePath");
                        }
                        m = patched;
                        self.check_target(ctx, &m)?;
                        if let Some(o) = d["mappings"].as_object_mut() {
                            o.remove(&path);
                            o.insert(to.clone(), m.clone());
                        }
                        self.save_domain(ctx, &d);
                        OpOutput::json(mapping_view(&to, &m))
                    }
                    _ => {
                        if let Some(o) = d["mappings"].as_object_mut() {
                            o.remove(&path);
                        }
                        self.save_domain(ctx, &d);
                        OpOutput::empty(202)
                    }
                }
            }
        })
    }

    pub(crate) fn vpc_link_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let (account, region) = scope(ctx);
        let id = input.param("vpcLinkId").unwrap_or_default().to_string();
        let prefix = format!("{account}/{region}/");
        // Links of the HTTP API kind share the store and are not REST links.
        let rest = |v: &Value| v["targetArns"].is_array();
        let found = || {
            self.host
                .state
                .get(VPC_LINKS_NS, &ctx.sandbox, &format!("{prefix}{id}"))
                .filter(rest)
                .ok_or_else(|| not_found("VPC link", &id))
        };
        let put = |v: &Value| {
            let key = format!("{prefix}{}", v["id"].as_str().unwrap_or_default());
            self.host
                .state
                .put(VPC_LINKS_NS, &ctx.sandbox, &key, v.clone());
        };
        Ok(match op {
            "CreateVpcLink" => {
                let b: Map<String, Value> = members(&input.body);
                if b.get("name")
                    .and_then(Value::as_str)
                    .is_none_or(str::is_empty)
                {
                    return Err(bad_request("A name is required"));
                }
                if b.get("targetArns")
                    .and_then(Value::as_array)
                    .is_none_or(|a| a.len() != 1)
                {
                    return Err(bad_request("Exactly one target ARN is required"));
                }
                let mut v = Value::Object(b);
                v["id"] = json!(self.id(6));
                v["status"] = json!("AVAILABLE");
                put(&v);
                OpOutput::json_status(202, v)
            }
            "GetVpcLinks" => items(
                self.host
                    .state
                    .list(VPC_LINKS_NS, &ctx.sandbox, &prefix)
                    .into_iter()
                    .map(|(_, v)| v)
                    .filter(rest)
                    .collect(),
            ),
            "GetVpcLink" => OpOutput::json(found()?),
            "UpdateVpcLink" => {
                let mut v = found()?;
                patch::apply(
                    &mut v,
                    &input.body,
                    &[
                        ("name", "name", Kind::Text),
                        ("description", "description", Kind::Text),
                    ],
                )?;
                put(&v);
                OpOutput::json(v)
            }
            _ => {
                found()?;
                self.host
                    .state
                    .delete(VPC_LINKS_NS, &ctx.sandbox, &format!("{prefix}{id}"));
                OpOutput::empty(202)
            }
        })
    }
}
