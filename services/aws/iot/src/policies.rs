//! IoT policies, and what is attached to what.

use crate::common::{
    all, check_name, conflict, exists, invalid, load, page, save, strings, Req, R,
};
use crate::Iot;
use mcle_sdk::CloudError;
use serde_json::{json, Value};

const MAX_VERSIONS: usize = 5;

fn check_document(document: &str) -> R<()> {
    let malformed = |why: &str| CloudError::invalid(why).with_code("MalformedPolicyException");
    if document.chars().filter(|c| !c.is_whitespace()).count() > 2048 {
        return Err(malformed(
            "the policy document is longer than 2048 characters",
        ));
    }
    let parsed: Value =
        serde_json::from_str(document).map_err(|_| malformed("the policy is not JSON"))?;
    let statements = match &parsed["Statement"] {
        Value::Array(a) => a.clone(),
        v @ Value::Object(_) => vec![v.clone()],
        _ => return Err(malformed("the policy needs a Statement")),
    };
    for s in statements {
        if !matches!(s["Effect"].as_str(), Some("Allow" | "Deny")) || s["Action"].is_null() {
            return Err(malformed("each statement needs an Effect and an Action"));
        }
    }
    Ok(())
}

impl Iot {
    fn policy(&self, req: &Req) -> R<(String, Value)> {
        let name = req.required("policyName")?;
        let p = load(&self.policies, req, &name, "Policy")?;
        Ok((name, p))
    }

    /// The names of the policies attached to `target`.
    pub(crate) fn policies_of(&self, req: &Req, target: &str) -> Vec<String> {
        all(&self.policies, req)
            .into_iter()
            .filter(|(_, p)| strings(&p["targets"]).iter().any(|t| t == target))
            .map(|(n, _)| n)
            .collect()
    }

    pub(crate) fn unattach(&self, req: &Req, name: &str, target: &str) -> R<()> {
        let mut p = load(&self.policies, req, name, "Policy")?;
        let mut targets = strings(&p["targets"]);
        targets.retain(|t| t != target);
        p["targets"] = json!(targets);
        save(&self.policies, req, name, &p)
    }

    fn attach(&self, req: &Req, target: &str) -> R<Value> {
        let (name, mut p) = self.policy(req)?;
        match target.strip_prefix(&req.arn("thinggroup/")) {
            Some(group) => {
                load(&self.groups, req, group, "Thing group")?;
            }
            None => self.principal(req, target)?,
        }
        let mut targets = strings(&p["targets"]);
        if !targets.iter().any(|t| t == target) {
            targets.push(target.to_string());
            p["targets"] = json!(targets);
            save(&self.policies, req, &name, &p)?;
        }
        Ok(json!({}))
    }

    fn detach(&self, req: &Req, target: &str) -> R<Value> {
        let (name, _) = self.policy(req)?;
        self.unattach(req, &name, target)?;
        Ok(json!({}))
    }

    fn listed(req: &Req, names: Vec<String>) -> Vec<Value> {
        names
            .into_iter()
            .map(|n| {
                let arn = req.arn(&format!("policy/{n}"));
                json!({ "policyName": n, "policyArn": arn })
            })
            .collect()
    }

    pub(crate) fn policies_op(&self, req: &Req, op: &str) -> Option<R<Value>> {
        Some(match op {
            "CreatePolicy" => self.create_policy(req),
            "GetPolicy" => self.get_policy(req),
            "DeletePolicy" => self.delete_policy(req),
            "ListPolicies" => {
                let names = all(&self.policies, req)
                    .into_iter()
                    .map(|(n, _)| n)
                    .collect();
                page(req, "policies", Self::listed(req, names), true)
            }
            "CreatePolicyVersion" => self.create_version(req),
            "GetPolicyVersion" => self.get_version(req),
            "ListPolicyVersions" => self.list_versions(req),
            "DeletePolicyVersion" => self.delete_version(req),
            "SetDefaultPolicyVersion" => self.set_default(req),
            "AttachPolicy" => req.required("target").and_then(|t| self.attach(req, &t)),
            "DetachPolicy" => req.required("target").and_then(|t| self.detach(req, &t)),
            "AttachPrincipalPolicy" => self
                .principal_header(req, "x-amzn-iot-principal")
                .and_then(|t| self.attach(req, &t)),
            "DetachPrincipalPolicy" => self
                .principal_header(req, "x-amzn-iot-principal")
                .and_then(|t| self.detach(req, &t)),
            "ListAttachedPolicies" => req.required("target").and_then(|t| {
                let mut names = self.policies_of(req, &t);
                // The groups a thing group is in pass their policies down.
                if req.flag("recursive") {
                    if let Some(group) = t.strip_prefix(&req.arn("thinggroup/")) {
                        let mut at = group.to_string();
                        while let Some(parent) = self
                            .groups
                            .get(&req.ctx.sandbox, &req.key(&at))
                            .and_then(|g| g["parent"].as_str().map(str::to_string))
                        {
                            names.extend(
                                self.policies_of(req, &req.arn(&format!("thinggroup/{parent}"))),
                            );
                            at = parent;
                        }
                        names.sort();
                        names.dedup();
                    }
                }
                page(req, "policies", Self::listed(req, names), true)
            }),
            "ListPrincipalPolicies" => {
                self.principal_header(req, "x-amzn-iot-principal")
                    .and_then(|t| {
                        let names = self.policies_of(req, &t);
                        page(req, "policies", Self::listed(req, names), true)
                    })
            }
            "ListTargetsForPolicy" => self.policy(req).and_then(|(_, p)| {
                page(
                    req,
                    "targets",
                    strings(&p["targets"])
                        .into_iter()
                        .map(Value::String)
                        .collect(),
                    true,
                )
            }),
            "ListPolicyPrincipals" => {
                self.principal_header(req, "x-amzn-iot-policy")
                    .and_then(|name| {
                        let p = load(&self.policies, req, &name, "Policy")?;
                        let items = strings(&p["targets"])
                            .into_iter()
                            .map(Value::String)
                            .collect();
                        page(req, "principals", items, true)
                    })
            }
            "AttachThingPrincipal" => self.attach_thing(req),
            "DetachThingPrincipal" => self.detach_thing(req),
            "ListThingPrincipals" => self.thing_principals(req, false),
            "ListThingPrincipalsV2" => self.thing_principals(req, true),
            "ListPrincipalThings" => self.principal_things(req),
            _ => return None,
        })
    }

    fn principal_header(&self, req: &Req, header: &str) -> R<String> {
        req.input
            .header(header)
            .map(str::to_string)
            .ok_or_else(|| invalid(format!("the {header} header is required")))
    }

    fn create_policy(&self, req: &Req) -> R<Value> {
        let name = req.required("policyName")?;
        check_name("policyName", &name, 128, "+=,.@")?;
        let document = req.required("policyDocument")?;
        check_document(&document)?;
        if self
            .policies
            .get(&req.ctx.sandbox, &req.key(&name))
            .is_some()
        {
            return Err(exists(format!("Policy {name} already exists")));
        }
        let arn = req.arn(&format!("policy/{name}"));
        self.set_tags(req, &arn, &req.body()["tags"])?;
        let now = self.now();
        let record = json!({
            "versions": { "1": { "document": document, "created": now } },
            "default": "1", "next": 2, "targets": [], "created": now, "modified": now,
        });
        save(&self.policies, req, &name, &record)?;
        Ok(json!({
            "policyName": name, "policyArn": arn, "policyDocument": document,
            "policyVersionId": "1",
        }))
    }

    fn get_policy(&self, req: &Req) -> R<Value> {
        let (name, p) = self.policy(req)?;
        let default = p["default"].as_str().unwrap_or_default();
        Ok(json!({
            "policyName": name,
            "policyArn": req.arn(&format!("policy/{name}")),
            "policyDocument": p["versions"][default]["document"],
            "defaultVersionId": default,
            "creationDate": p["created"],
            "lastModifiedDate": p["modified"],
        }))
    }

    fn delete_policy(&self, req: &Req) -> R<Value> {
        let (name, p) = self.policy(req)?;
        if !strings(&p["targets"]).is_empty() {
            return Err(conflict(
                "DeleteConflictException",
                "the policy is attached to a target",
            ));
        }
        if p["versions"].as_object().is_some_and(|v| v.len() > 1) {
            return Err(conflict(
                "DeleteConflictException",
                "delete the policy's other versions first",
            ));
        }
        self.policies.delete(&req.ctx.sandbox, &req.key(&name));
        self.drop_tags(req, &req.arn(&format!("policy/{name}")));
        Ok(json!({}))
    }

    fn create_version(&self, req: &Req) -> R<Value> {
        let (name, mut p) = self.policy(req)?;
        let document = req.required("policyDocument")?;
        check_document(&document)?;
        if p["versions"].as_object().map_or(0, |v| v.len()) >= MAX_VERSIONS {
            return Err(conflict(
                "VersionsLimitExceededException",
                "a policy keeps at most 5 versions",
            ));
        }
        let id = p["next"].as_i64().unwrap_or(2).to_string();
        let now = self.now();
        p["versions"][&id] = json!({ "document": document, "created": now });
        p["next"] = json!(p["next"].as_i64().unwrap_or(2) + 1);
        let default = req.flag("setAsDefault");
        if default {
            p["default"] = json!(id);
        }
        p["modified"] = json!(now);
        save(&self.policies, req, &name, &p)?;
        Ok(json!({
            "policyArn": req.arn(&format!("policy/{name}")), "policyDocument": document,
            "policyVersionId": id, "isDefaultVersion": default,
        }))
    }

    fn version(&self, req: &Req) -> R<(String, Value, String)> {
        let (name, p) = self.policy(req)?;
        let id = req.required("policyVersionId")?;
        if p["versions"][&id].is_null() {
            return Err(crate::common::missing(format!(
                "Policy {name} has no version {id}"
            )));
        }
        Ok((name, p, id))
    }

    fn get_version(&self, req: &Req) -> R<Value> {
        let (name, p, id) = self.version(req)?;
        Ok(json!({
            "policyName": name,
            "policyArn": req.arn(&format!("policy/{name}")),
            "policyDocument": p["versions"][&id]["document"],
            "policyVersionId": id,
            "isDefaultVersion": p["default"] == id.as_str(),
            "creationDate": p["versions"][&id]["created"],
            "lastModifiedDate": p["modified"],
        }))
    }

    fn list_versions(&self, req: &Req) -> R<Value> {
        let (_, p) = self.policy(req)?;
        let mut items: Vec<Value> = p["versions"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(id, v)| {
                json!({ "versionId": id, "isDefaultVersion": p["default"] == id.as_str(),
                        "createDate": v["created"] })
            })
            .collect();
        items.sort_by_key(|v| v["versionId"].as_str().and_then(|i| i.parse::<i64>().ok()));
        Ok(json!({ "policyVersions": items }))
    }

    fn delete_version(&self, req: &Req) -> R<Value> {
        let (name, mut p, id) = self.version(req)?;
        if p["default"] == id.as_str() {
            return Err(conflict(
                "DeleteConflictException",
                "the default version cannot be deleted",
            ));
        }
        if let Some(v) = p["versions"].as_object_mut() {
            v.remove(&id);
        }
        save(&self.policies, req, &name, &p)?;
        Ok(json!({}))
    }

    fn set_default(&self, req: &Req) -> R<Value> {
        let (name, mut p, id) = self.version(req)?;
        p["default"] = json!(id);
        p["modified"] = json!(self.now());
        save(&self.policies, req, &name, &p)?;
        Ok(json!({}))
    }

    fn attach_thing(&self, req: &Req) -> R<Value> {
        let principal = self.principal_header(req, "x-amzn-principal")?;
        let (name, mut t) = self.named_thing(req)?;
        self.principal(req, &principal)?;
        let kind = req
            .arg("thingPrincipalType")
            .unwrap_or_else(|| "NON_EXCLUSIVE_THING".into());
        let exclusive = |k: &Value| k == "EXCLUSIVE_THING";
        let taken = all(&self.things, req).iter().any(|(n, other)| {
            let have = &other["principals"][&principal];
            n != &name && !have.is_null() && (exclusive(have) || kind == "EXCLUSIVE_THING")
        });
        if taken {
            return Err(invalid(
                "an exclusive principal can be attached to one thing only",
            ));
        }
        t["principals"][&principal] = json!(kind);
        save(&self.things, req, &name, &t)?;
        Ok(json!({}))
    }

    fn detach_thing(&self, req: &Req) -> R<Value> {
        let principal = self.principal_header(req, "x-amzn-principal")?;
        let (name, mut t) = self.named_thing(req)?;
        if let Some(p) = t["principals"].as_object_mut() {
            p.remove(&principal);
        }
        save(&self.things, req, &name, &t)?;
        Ok(json!({}))
    }

    fn thing_principals(&self, req: &Req, typed: bool) -> R<Value> {
        let (_, t) = self.named_thing(req)?;
        let items = t["principals"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(p, kind)| {
                if typed {
                    json!({ "principal": p, "thingPrincipalType": kind })
                } else {
                    json!(p)
                }
            })
            .collect();
        let member = if typed {
            "thingPrincipalObjects"
        } else {
            "principals"
        };
        page(req, member, items, false)
    }

    fn principal_things(&self, req: &Req) -> R<Value> {
        let principal = self.principal_header(req, "x-amzn-principal")?;
        let items = all(&self.things, req)
            .into_iter()
            .filter(|(_, t)| !t["principals"][&principal].is_null())
            .map(|(n, _)| json!(n))
            .collect();
        page(req, "things", items, false)
    }
}
