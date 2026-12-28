//! Tag defaults, network sources, and moving compartments and tag namespaces. Tag defaults are
//! not applied to new resources, and policy conditions do not read network sources.

use crate::{not_found, one, Identity};
use mcle_cloud_oci::identity;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{CloudError, OpInput, OpOutput, RequestContext};
use serde_json::{json, Value};
use time::format_description::well_known::Rfc3339;

fn invalid(msg: String) -> CloudError {
    CloudError::invalid(msg).with_code("InvalidParameter")
}

impl Identity {
    pub(crate) fn extra_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Option<Result<OpOutput, CloudError>> {
        let (kind, ocid, id_param, required): (_, _, _, &[&str]) = match op {
            "MoveCompartment" => return Some(self.move_compartment(ctx, input)),
            "ChangeTagNamespaceCompartment" => return Some(self.move_namespace(ctx, input)),
            o if o.ends_with("TagDefault") || o.ends_with("TagDefaults") => (
                "tagDefault",
                "tagdefault",
                "tagDefaultId",
                &["compartmentId", "tagDefinitionId", "value"],
            ),
            o if o.ends_with("NetworkSource") || o.ends_with("NetworkSources") => (
                "networkSource",
                "networksource",
                "networkSourceId",
                &["compartmentId", "name", "description"],
            ),
            _ => return None,
        };
        let id = input.param(id_param).unwrap_or_default();
        Some(if op.starts_with("Create") {
            self.create_extra(ctx, kind, ocid, required, input)
        } else if op.starts_with("List") {
            let items: Vec<Value> = identity::all(&self.host, &ctx.sandbox, kind)
                .into_iter()
                .filter(|r| {
                    ["compartmentId", "tagDefinitionId", "name"]
                        .iter()
                        .all(|k| input.query(k).is_none_or(|q| r[*k] == q))
                })
                .collect();
            Ok(OpOutput::json(json!(items)))
        } else if op.starts_with("Get") {
            self.get(ctx, kind, id).map(one)
        } else if op.starts_with("Update") {
            self.get(ctx, kind, id).and_then(|mut v| {
                if let (Some(dst), Some(src)) = (v.as_object_mut(), input.body.as_object()) {
                    for (k, value) in src {
                        if !matches!(k.as_str(), "id" | "compartmentId" | "tagDefinitionId") {
                            dst.insert(k.clone(), value.clone());
                        }
                    }
                }
                self.put(ctx, kind, &v)?;
                Ok(one(v))
            })
        } else {
            self.get(ctx, kind, id).map(|_| {
                identity::store(&self.host).delete(&ctx.sandbox, &format!("{kind}/{id}"));
                OpOutput::empty(204)
            })
        })
    }

    fn create_extra(
        &self,
        ctx: &RequestContext,
        kind: &str,
        ocid: &str,
        required: &[&str],
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let mut body = input.body.as_object().cloned().unwrap_or_default();
        for field in required {
            if body.get(*field).and_then(Value::as_str).is_none() {
                return Err(invalid(format!("{field} is required")));
            }
        }
        let existing = identity::all(&self.host, &ctx.sandbox, kind);
        if kind == "tagDefault" {
            let tag = body["tagDefinitionId"].as_str().unwrap_or_default();
            let found = identity::all(&self.host, &ctx.sandbox, "tagNamespace")
                .iter()
                .find_map(|ns| {
                    let ns_id = ns["id"].as_str()?;
                    identity::all(&self.host, &ctx.sandbox, &format!("tag/{ns_id}"))
                        .into_iter()
                        .find(|t| t["id"] == tag && t["lifecycleState"] != "DELETED")
                        .map(|t| (ns_id.to_string(), t))
                });
            let Some((ns_id, definition)) = found else {
                return Err(not_found("tag definition", tag));
            };
            if existing
                .iter()
                .any(|d| d["tagDefinitionId"] == tag && d["compartmentId"] == body["compartmentId"])
            {
                return Err(CloudError::new(
                    ErrorKind::Conflict,
                    "The compartment already has a default for this tag.",
                )
                .with_code("Conflict"));
            }
            body.insert("tagNamespaceId".into(), json!(ns_id));
            body.insert("tagDefinitionName".into(), definition["name"].clone());
            body.entry("isRequired").or_insert(json!(false));
        } else {
            if existing.iter().any(|s| s["name"] == body["name"]) {
                return Err(CloudError::new(
                    ErrorKind::Conflict,
                    "A network source with that name already exists.",
                )
                .with_code("Conflict"));
            }
            for list in ["publicSourceList", "virtualSourceList", "services"] {
                body.entry(list).or_insert(json!([]));
            }
            body.entry("freeformTags").or_insert(json!({}));
            body.entry("definedTags").or_insert(json!({}));
        }
        let now = self.host.clock.now().format(&Rfc3339).unwrap_or_default();
        body.insert(
            "id".into(),
            json!(format!("ocid1.{ocid}.oc1..{}", self.host.ids.hex(60))),
        );
        body.insert("lifecycleState".into(), json!("ACTIVE"));
        body.insert("timeCreated".into(), json!(now));
        let v = Value::Object(body);
        self.put(ctx, kind, &v)?;
        Ok(one(v))
    }

    fn move_compartment(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let id = input.param("compartmentId").unwrap_or_default();
        let target = input.body["targetCompartmentId"]
            .as_str()
            .unwrap_or_default();
        if target.is_empty() {
            return Err(invalid("targetCompartmentId is required".into()));
        }
        let mut compartment = self.get(ctx, "compartment", id)?;
        // Walking up from the target must not pass the compartment being moved.
        let all = identity::all(&self.host, &ctx.sandbox, "compartment");
        let mut at = target.to_string();
        for _ in 0..=all.len() {
            if at == id {
                return Err(invalid(
                    "A compartment cannot be moved into itself or its subtree.".into(),
                ));
            }
            match all.iter().find(|c| c["id"] == at.as_str()) {
                Some(c) => at = c["compartmentId"].as_str().unwrap_or_default().to_string(),
                None => break,
            }
        }
        if target != Self::tenancy(ctx) && !all.iter().any(|c| c["id"] == target) {
            return Err(not_found("compartment", target));
        }
        compartment["compartmentId"] = json!(target);
        self.put(ctx, "compartment", &compartment)?;
        // The move is done at once, so there is no work request to follow.
        Ok(OpOutput::empty(202))
    }

    fn move_namespace(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let id = input.param("tagNamespaceId").unwrap_or_default();
        let target = input.body["compartmentId"].as_str().unwrap_or_default();
        if target.is_empty() {
            return Err(invalid("compartmentId is required".into()));
        }
        let mut ns = self.get(ctx, "tagNamespace", id)?;
        ns["compartmentId"] = json!(target);
        self.put(ctx, "tagNamespace", &ns)?;
        Ok(OpOutput::empty(204))
    }
}
