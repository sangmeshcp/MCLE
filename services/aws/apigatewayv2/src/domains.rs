//! Custom domain names, API mappings and VPC links. These are records: MCLE's gateway serves
//! APIs on their execute-api hosts only.

use crate::{bad_request, conflict, list, members, not_found, scope, ApiGatewayV2};
use mcle_cloud_aws::apigw::NS;
use mcle_cloud_aws::apigw_domains::{DOMAINS_NS, REGIONAL_ZONE, ROOT_MAPPING, VPC_LINKS_NS};
use mcle_sdk::{CloudError, OpInput, OpOutput, RequestContext};
use serde_json::{json, Map, Value};

fn view(ctx: &RequestContext, d: &Value) -> Value {
    let (_, region) = scope(ctx);
    let target = d["targetId"].as_str().unwrap_or_default();
    json!({
        "domainName": d["domainName"],
        "apiMappingSelectionExpression": "$request.basepath",
        "domainNameConfigurations": [{
            "apiGatewayDomainName": format!("d-{target}.execute-api.{region}.amazonaws.com"),
            "certificateArn": d["certificateArn"],
            "domainNameStatus": "AVAILABLE",
            "endpointType": d["endpointType"],
            "hostedZoneId": REGIONAL_ZONE,
            "securityPolicy": d["securityPolicy"],
            "ipAddressType": "ipv4",
        }],
        "tags": d["tags"],
    })
}

fn mapping_view(path: &str, m: &Value) -> Value {
    json!({
        "apiId": m["apiId"],
        "apiMappingId": m["id"],
        "apiMappingKey": if path == ROOT_MAPPING { "" } else { path },
        "stage": m["stage"],
    })
}

/// The regional configuration a create or update carries.
fn configuration(b: &Map<String, Value>) -> Result<Option<(String, String)>, CloudError> {
    let Some(configs) = b.get("domainNameConfigurations").and_then(Value::as_array) else {
        return Ok(None);
    };
    let [c] = configs.as_slice() else {
        return Err(bad_request(
            "Exactly one domain name configuration is supported",
        ));
    };
    for (k, v) in c.as_object().into_iter().flatten() {
        let fine = match k.as_str() {
            "certificateArn" | "securityPolicy" | "certificateName" => true,
            "endpointType" => v == "REGIONAL",
            "ipAddressType" => v == "ipv4",
            _ => false,
        };
        if !fine && !v.is_null() {
            return Err(bad_request(format!("MCLE does not support {k} {v}")));
        }
    }
    let certificate = c["certificateArn"]
        .as_str()
        .ok_or_else(|| bad_request("CertificateArn is required"))?;
    let policy = c["securityPolicy"].as_str().unwrap_or("TLS_1_2");
    Ok(Some((certificate.to_string(), policy.to_string())))
}

impl ApiGatewayV2 {
    fn prefix(ctx: &RequestContext) -> String {
        let (account, region) = scope(ctx);
        format!("{account}/{region}/")
    }

    pub(crate) fn domain(&self, ctx: &RequestContext, name: &str) -> Result<Value, CloudError> {
        let key = format!("{}{}", Self::prefix(ctx), name.to_ascii_lowercase());
        self.host
            .state
            .get(DOMAINS_NS, &ctx.sandbox, &key)
            .ok_or_else(|| not_found("domain name", name))
    }

    pub(crate) fn save_domain(&self, ctx: &RequestContext, d: &Value) {
        let name = d["domainName"].as_str().unwrap_or_default();
        let key = format!("{}{}", Self::prefix(ctx), name.to_ascii_lowercase());
        self.host
            .state
            .put(DOMAINS_NS, &ctx.sandbox, &key, d.clone());
    }

    pub(crate) fn domain_op(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let name = input.param("DomainName").unwrap_or_default().to_string();
        let b = members(&input.body);
        let unsupported = |k: &&str| b.contains_key(*k);
        if let Some(k) = ["mutualTlsAuthentication", "routingMode"]
            .iter()
            .find(|k| unsupported(k))
        {
            return Err(bad_request(format!("MCLE does not support {k}")));
        }
        Ok(match ctx.op.as_str() {
            "CreateDomainName" => {
                let name = b
                    .get("domainName")
                    .and_then(Value::as_str)
                    .filter(|n| n.contains('.'))
                    .ok_or_else(|| bad_request("A domain name is required"))?;
                if self.domain(ctx, name).is_ok() {
                    return Err(conflict("The domain name you provided already exists."));
                }
                let (certificate, policy) = configuration(&b)?
                    .ok_or_else(|| bad_request("DomainNameConfigurations is required"))?;
                let d = json!({
                    "domainName": name,
                    "certificateArn": certificate,
                    "endpointType": "REGIONAL",
                    "securityPolicy": policy,
                    "createdDate": self.host.clock.now().unix_timestamp(),
                    "targetId": self.id(12),
                    "tags": b.get("tags").cloned().unwrap_or_else(|| json!({})),
                    "mappings": {},
                });
                self.save_domain(ctx, &d);
                OpOutput::json_status(201, view(ctx, &d))
            }
            "GetDomainName" => OpOutput::json(view(ctx, &self.domain(ctx, &name)?)),
            "GetDomainNames" => list(
                self.host
                    .state
                    .list(DOMAINS_NS, &ctx.sandbox, &Self::prefix(ctx))
                    .iter()
                    .map(|(_, d)| view(ctx, d)),
            ),
            "UpdateDomainName" => {
                let mut d = self.domain(ctx, &name)?;
                if let Some((certificate, policy)) = configuration(&b)? {
                    d["certificateArn"] = json!(certificate);
                    d["securityPolicy"] = json!(policy);
                    self.save_domain(ctx, &d);
                }
                OpOutput::json(view(ctx, &d))
            }
            _ => {
                self.domain(ctx, &name)?;
                let key = format!("{}{}", Self::prefix(ctx), name.to_ascii_lowercase());
                self.host.state.delete(DOMAINS_NS, &ctx.sandbox, &key);
                OpOutput::empty(204)
            }
        })
    }

    pub(crate) fn mapping_op(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let mut d = self.domain(ctx, input.param("DomainName").unwrap_or_default())?;
        let id = input.param("ApiMappingId").unwrap_or_default().to_string();
        let found = d["mappings"]
            .as_object()
            .into_iter()
            .flatten()
            .find(|(_, m)| m["id"] == id.as_str())
            .map(|(p, m)| (p.clone(), m.clone()));
        let found = || found.clone().ok_or_else(|| not_found("API mapping", &id));
        Ok(match ctx.op.as_str() {
            "GetApiMappings" => list(
                d["mappings"]
                    .as_object()
                    .into_iter()
                    .flatten()
                    .map(|(p, m)| mapping_view(p, m)),
            ),
            "GetApiMapping" => {
                let (path, m) = found()?;
                OpOutput::json(mapping_view(&path, &m))
            }
            "DeleteApiMapping" => {
                let (path, _) = found()?;
                if let Some(o) = d["mappings"].as_object_mut() {
                    o.remove(&path);
                }
                self.save_domain(ctx, &d);
                OpOutput::empty(204)
            }
            op => {
                let b = members(&input.body);
                let (old, mut m) = if op == "UpdateApiMapping" {
                    let (path, m) = found()?;
                    (Some(path), m)
                } else {
                    (None, json!({"id": self.id(6)}))
                };
                for k in ["apiId", "stage"] {
                    if let Some(v) = b.get(k) {
                        m[k] = v.clone();
                    }
                }
                let path = match b.get("apiMappingKey").and_then(Value::as_str) {
                    Some(k) if !k.trim_matches('/').is_empty() => k.trim_matches('/').to_string(),
                    Some(_) => ROOT_MAPPING.to_string(),
                    None => old.clone().unwrap_or_else(|| ROOT_MAPPING.to_string()),
                };
                if old.as_deref() != Some(&path) && d["mappings"].get(&path).is_some() {
                    return Err(conflict(
                        "ApiMapping key already exists for this domain name",
                    ));
                }
                let (account, region) = scope(ctx);
                let api = m["apiId"].as_str().unwrap_or_default();
                let doc = self
                    .host
                    .state
                    .get(NS, &ctx.sandbox, &format!("{account}/{region}/{api}"))
                    .ok_or_else(|| not_found("API", api))?;
                let stage = m["stage"].as_str().unwrap_or_default();
                if doc["stages"].get(stage).is_none() {
                    return Err(not_found("Stage", stage));
                }
                if let Some(o) = d["mappings"].as_object_mut() {
                    if let Some(old) = &old {
                        o.remove(old);
                    }
                    o.insert(path.clone(), m.clone());
                }
                self.save_domain(ctx, &d);
                let status = if old.is_some() { 200 } else { 201 };
                OpOutput::json_status(status, mapping_view(&path, &m))
            }
        })
    }

    pub(crate) fn vpc_link_op(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let id = input.param("VpcLinkId").unwrap_or_default().to_string();
        let prefix = Self::prefix(ctx);
        // REST API links share the store.
        let http = |v: &Value| v["vpcLinkId"].is_string();
        let found = || {
            self.host
                .state
                .get(VPC_LINKS_NS, &ctx.sandbox, &format!("{prefix}{id}"))
                .filter(http)
                .ok_or_else(|| not_found("VPC link", &id))
        };
        let put = |v: &Value| {
            let key = format!("{prefix}{}", v["vpcLinkId"].as_str().unwrap_or_default());
            self.host
                .state
                .put(VPC_LINKS_NS, &ctx.sandbox, &key, v.clone());
        };
        let b = members(&input.body);
        Ok(match ctx.op.as_str() {
            "CreateVpcLink" => {
                if b.get("name")
                    .and_then(Value::as_str)
                    .is_none_or(str::is_empty)
                {
                    return Err(bad_request("Name is required"));
                }
                if b.get("subnetIds")
                    .and_then(Value::as_array)
                    .is_none_or(Vec::is_empty)
                {
                    return Err(bad_request("SubnetIds is required"));
                }
                let mut v = Value::Object(b.clone());
                v["vpcLinkId"] = json!(self.id(6));
                v.as_object_mut()
                    .map(|o| o.entry("securityGroupIds").or_insert(json!([])));
                v["createdDate"] = json!(self.now());
                v["vpcLinkStatus"] = json!("AVAILABLE");
                v["vpcLinkVersion"] = json!("V2");
                put(&v);
                OpOutput::json_status(201, v)
            }
            "GetVpcLinks" => list(
                self.host
                    .state
                    .list(VPC_LINKS_NS, &ctx.sandbox, &prefix)
                    .into_iter()
                    .map(|(_, v)| v)
                    .filter(http),
            ),
            "GetVpcLink" => OpOutput::json(found()?),
            "UpdateVpcLink" => {
                let mut v = found()?;
                if let Some(n) = b.get("name") {
                    v["name"] = n.clone();
                }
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
