//! Private DNS (views, resolvers and their endpoints), traffic steering and TSIG keys.
//! These are records: the DNS server answers from zones, not from them.

use crate::{Dns, ATTACHMENT, ENDPOINT, KINDS, POLICY, RESOLVER, TSIG, VIEW, ZONE};
use mcle_cloud_oci::ocid::{self, defaults, Kind};
use mcle_sdk::{CloudError, OpInput, OpOutput, RequestContext};
use serde_json::{json, Map, Value};

/// Every VCN has a resolver, which the service makes and removes with the VCN.
static VCN: Kind = Kind::new("Vcn", "Vcns", "vcnId", "vcn", "AVAILABLE");

pub(crate) fn fill(kind: &Kind, b: &mut Map<String, Value>) -> Result<(), CloudError> {
    let required: &[&str] = match kind.noun {
        "View" => &["compartmentId"],
        "SteeringPolicy" => &["compartmentId", "displayName", "template"],
        "TsigKey" => &["compartmentId", "name", "algorithm", "secret"],
        _ => &[],
    };
    for field in required {
        if b.get(*field).and_then(Value::as_str).is_none() {
            return Err(ocid::invalid(format!("{field} is required")));
        }
    }
    match kind.noun {
        "View" => defaults(b, json!({"isProtected": false})),
        "SteeringPolicy" => defaults(
            b,
            json!({"ttl": 30, "healthCheckMonitorId": null, "answers": [], "rules": []}),
        ),
        _ => {}
    }
    Ok(())
}

impl Dns {
    pub(crate) fn private(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Option<Result<OpOutput, CloudError>> {
        Some(match op {
            "ListResolvers" => Ok(OpOutput::json(json!(self.resolvers(ctx, input)))),
            "GetResolver" => self.resolver(ctx, input).map(ocid::one),
            "UpdateResolver" => self.resolver(ctx, input).and_then(|r| {
                let id = r["id"].as_str().unwrap_or_default();
                for view in input.body["attachedViews"].as_array().into_iter().flatten() {
                    let view = view["viewId"].as_str().unwrap_or_default();
                    self.ocids.get(ctx, &KINDS[VIEW], view)?;
                }
                self.ocids
                    .update(ctx, &KINDS[RESOLVER], id, &input.body)
                    .map(ocid::one)
            }),
            "ChangeResolverCompartment" => self.resolver(ctx, input).and_then(|_| {
                self.ocids
                    .serve(ctx, &KINDS, op, input, &fill)
                    .unwrap_or_else(|| Err(CloudError::not_implemented("dns", op)))
            }),
            "CreateResolverEndpoint"
            | "GetResolverEndpoint"
            | "ListResolverEndpoints"
            | "UpdateResolverEndpoint"
            | "DeleteResolverEndpoint" => self.endpoint(ctx, op, input),
            "DeleteView" => {
                let id = input.param("viewId").unwrap_or_default();
                self.ocids
                    .refuse_children(ctx, &KINDS[ZONE], "viewId", id)
                    .and_then(|()| self.ocids.delete(ctx, &KINDS[VIEW], id))
                    .map(|_| OpOutput::empty(204))
            }
            "CreateSteeringPolicyAttachment" => self.attach(ctx, input),
            "ListSteeringPolicyAttachments" => {
                let list: Vec<Value> = self
                    .ocids
                    .all(ctx, &KINDS[ATTACHMENT], input.query("compartmentId"))
                    .into_iter()
                    .filter(|a| {
                        [
                            ("steeringPolicyId", "steeringPolicyId"),
                            ("zoneId", "zoneId"),
                        ]
                        .iter()
                        .all(|(q, f)| input.query(q).is_none_or(|v| a[*f] == v))
                            && input.query("domain").is_none_or(|v| a["domainName"] == v)
                    })
                    .collect();
                Ok(OpOutput::json(json!(list)))
            }
            "DeleteSteeringPolicy" => {
                let id = input.param("steeringPolicyId").unwrap_or_default();
                self.ocids
                    .refuse_children(ctx, &KINDS[ATTACHMENT], "steeringPolicyId", id)
                    .and_then(|()| self.ocids.delete(ctx, &KINDS[POLICY], id))
                    .map(|_| OpOutput::empty(204))
            }
            "CreateTsigKey" => {
                let mut body = input.body.as_object().cloned().unwrap_or_default();
                let name = body.get("name").cloned().unwrap_or_default();
                if self
                    .ocids
                    .all(ctx, &KINDS[TSIG], None)
                    .iter()
                    .any(|k| k["name"] == name)
                {
                    return Some(Err(ocid::conflict("A TSIG key with that name exists")));
                }
                fill(&KINDS[TSIG], &mut body)
                    .and_then(|()| self.ocids.create(ctx, &KINDS[TSIG], body))
                    .map(ocid::one)
            }
            _ => return None,
        })
    }

    /// The resolver of `vcn`, made on first sight.
    fn resolver_of(&self, ctx: &RequestContext, vcn: &Value) -> Result<Value, CloudError> {
        let vcn_id = vcn["id"].as_str().unwrap_or_default();
        let id = vcn_id.replacen(".vcn.", ".dnsresolver.", 1);
        if let Ok(found) = self.ocids.get(ctx, &KINDS[RESOLVER], &id) {
            return Ok(found);
        }
        let view = self.ocids.new_ocid(ctx, KINDS[VIEW].ocid);
        let name = vcn["displayName"].clone();
        let record = |v: Value| v.as_object().cloned().unwrap_or_default();
        self.ocids.create(
            ctx,
            &KINDS[VIEW],
            record(json!({"id": view, "compartmentId": vcn["compartmentId"],
                "displayName": name, "isProtected": true})),
        )?;
        self.ocids.create(
            ctx,
            &KINDS[RESOLVER],
            record(json!({"id": id, "compartmentId": vcn["compartmentId"],
                "attachedVcnId": vcn_id, "displayName": name, "defaultViewId": view,
                "isProtected": true, "endpoints": [], "attachedViews": [], "rules": []})),
        )
    }

    fn resolvers(&self, ctx: &RequestContext, input: &OpInput) -> Vec<Value> {
        let compartment = input.query("compartmentId");
        for vcn in self.ocids.all(ctx, &VCN, compartment) {
            // A resolver that cannot be made is left out of the list.
            let _ = self.resolver_of(ctx, &vcn);
        }
        self.ocids
            .all(ctx, &KINDS[RESOLVER], compartment)
            .into_iter()
            .filter(|r| {
                self.ocids.alive(
                    &ctx.sandbox,
                    &VCN,
                    r["attachedVcnId"].as_str().unwrap_or_default(),
                )
            })
            .filter(|r| {
                input
                    .query("displayName")
                    .is_none_or(|n| r["displayName"] == n)
            })
            .collect()
    }

    fn resolver(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        let id = input.param("resolverId").unwrap_or_default();
        let vcn = id.replacen(".dnsresolver.", ".vcn.", 1);
        let vcn = self
            .ocids
            .get(ctx, &VCN, &vcn)
            .map_err(|_| ocid::not_found("Resolver", id))?;
        self.resolver_of(ctx, &vcn)
    }

    /// Endpoints are named within their resolver.
    fn endpoint(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let resolver = self.resolver(ctx, input)?;
        let rid = resolver["id"].as_str().unwrap_or_default().to_string();
        let ours: Vec<Value> = self
            .ocids
            .all(ctx, &KINDS[ENDPOINT], None)
            .into_iter()
            .filter(|e| e["resolverId"] == rid.as_str())
            .collect();
        let found = || {
            let name = input.param("resolverEndpointName").unwrap_or_default();
            ours.iter()
                .find(|e| e["name"] == name)
                .cloned()
                .ok_or_else(|| ocid::not_found("ResolverEndpoint", name))
        };
        match op {
            "CreateResolverEndpoint" => {
                let mut body = input.body.as_object().cloned().unwrap_or_default();
                let name = body.get("name").cloned().unwrap_or_default();
                if name.as_str().is_none_or(str::is_empty) {
                    return Err(ocid::invalid("name is required"));
                }
                if ours.iter().any(|e| e["name"] == name) {
                    return Err(ocid::conflict("An endpoint with that name exists"));
                }
                body.insert("resolverId".into(), json!(rid));
                body.insert("compartmentId".into(), resolver["compartmentId"].clone());
                defaults(
                    &mut body,
                    json!({"endpointType": "VNIC", "isForwarding": false, "isListening": false,
                        "forwardingAddress": null, "listeningAddress": null, "nsgIds": []}),
                );
                self.ocids
                    .create(ctx, &KINDS[ENDPOINT], body)
                    .map(ocid::one)
            }
            "GetResolverEndpoint" => found().map(ocid::one),
            "ListResolverEndpoints" => Ok(OpOutput::json(json!(ours))),
            "UpdateResolverEndpoint" => {
                let e = found()?;
                let id = e["id"].as_str().unwrap_or_default();
                self.ocids
                    .update(ctx, &KINDS[ENDPOINT], id, &input.body)
                    .map(ocid::one)
            }
            _ => {
                let e = found()?;
                let id = e["id"].as_str().unwrap_or_default();
                self.ocids.delete(ctx, &KINDS[ENDPOINT], id)?;
                Ok(OpOutput::empty(204))
            }
        }
    }

    fn attach(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput, CloudError> {
        let mut body = input.body.as_object().cloned().unwrap_or_default();
        let get = |k: &str| {
            input.body[k]
                .as_str()
                .ok_or_else(|| ocid::invalid(format!("{k} is required")))
        };
        self.ocids
            .get(ctx, &KINDS[POLICY], get("steeringPolicyId")?)?;
        let zone = self.ocids.get(ctx, &KINDS[ZONE], get("zoneId")?)?;
        let domain = get("domainName")?.trim_end_matches('.');
        let name = zone["name"].as_str().unwrap_or_default();
        if domain != name && !domain.ends_with(&format!(".{name}")) {
            return Err(ocid::invalid(format!("{domain} is not in zone {name}")));
        }
        let taken = self
            .ocids
            .all(ctx, &KINDS[ATTACHMENT], None)
            .iter()
            .any(|a| a["zoneId"] == zone["id"] && a["domainName"] == domain);
        if taken {
            return Err(ocid::conflict(format!(
                "{domain} already has a steering policy"
            )));
        }
        body.insert("domainName".into(), json!(domain));
        body.insert("compartmentId".into(), zone["compartmentId"].clone());
        defaults(&mut body, json!({"rtypes": ["A", "AAAA", "CNAME"]}));
        self.ocids
            .create(ctx, &KINDS[ATTACHMENT], body)
            .map(ocid::one)
    }
}
