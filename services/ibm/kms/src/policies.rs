//! Key aliases and key and instance policies. Policies MCLE cannot enforce are refused;
//! scheduled rotation is recorded but never runs.

use crate::{bad, collection, Kms, Req, KEY};
use mcle_cloud_ibm::records::{conflict, Kind};
use mcle_sdk::{CloudError, OpOutput};
use serde_json::{json, Value};

static POLICY: Kind = Kind::new("kms.instance_policy", "Instance policy");

const ALIAS_TYPE: &str = "application/vnd.ibm.kms.alias+json";
const POLICY_TYPE: &str = "application/vnd.ibm.kms.policy+json";
const INSTANCE_POLICIES: [&str; 3] = ["rotation", "dualAuthDelete", "metrics"];

fn unsupported(what: &str) -> CloudError {
    CloudError::not_implemented("kms", what)
}

/// The `rotation` and `dualAuthDelete` settings of a policy body.
fn check_rotation(v: &Value) -> Result<(), CloudError> {
    match v["interval_month"].as_u64() {
        Some(1..=12) => Ok(()),
        None if v["enabled"] == false => Ok(()),
        _ => Err(bad("interval_month must be from 1 to 12")),
    }
}

impl Kms {
    pub(crate) fn alias(&self, r: &Req, id: &str, op: &str) -> Result<OpOutput, CloudError> {
        let key = self.key(r, id)?;
        let kid = key["id"].as_str().unwrap_or_default().to_string();
        let alias = r.input.param("alias").unwrap_or_default().to_string();
        let mine: Vec<Value> = key["aliases"].as_array().cloned().unwrap_or_default();
        let now = self.records.now();
        let remove = op == "delete_key_alias";
        if remove {
            if !mine.iter().any(|a| *a == alias.as_str()) {
                return Err(mcle_cloud_ibm::access::not_found("Alias", &alias)
                    .with_code("ALIAS_NOT_FOUND_ERR"));
            }
        } else {
            let uuid_like = alias.len() == 36 && alias.matches('-').count() == 4;
            if !(2..=90).contains(&alias.len())
                || uuid_like
                || !alias
                    .chars()
                    .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_'))
            {
                return Err(bad("An alias is 2 to 90 letters, digits, - or _"));
            }
            if self.key(r, &alias).is_ok() {
                return Err(
                    conflict("The alias is already in use").with_code("KEY_ALIAS_EXISTS_ERR")
                );
            }
            if mine.len() >= 5 {
                return Err(bad("A key has at most five aliases").with_code("KEY_ALIAS_QUOTA_ERR"));
            }
        }
        self.records.modify(r.ctx, &KEY, &kid, |k| {
            let mut a = mine;
            if remove {
                a.retain(|x| *x != alias.as_str());
            } else {
                a.push(json!(alias));
            }
            k["aliases"] = json!(a);
            k["lastUpdateDate"] = json!(now);
            Ok(())
        })?;
        Ok(if remove {
            OpOutput::empty(204)
        } else {
            OpOutput::json_status(
                201,
                collection(
                    ALIAS_TYPE,
                    vec![json!({"keyId": kid, "alias": alias, "creationDate": now,
                        "createdBy": r.ctx.principal.id})],
                ),
            )
        })
    }

    pub(crate) fn key_policy(&self, r: &Req, id: &str, op: &str) -> Result<OpOutput, CloudError> {
        let key = self.key(r, id)?;
        let kid = key["id"].as_str().unwrap_or_default().to_string();
        let wanted = r.input.query("policy");
        let mut policies: Vec<Value> = key["_policies"].as_array().cloned().unwrap_or_default();
        if op == "put_policy" {
            let now = self.records.now();
            let resources = r.input.body["resources"]
                .as_array()
                .filter(|a| !a.is_empty())
                .ok_or_else(|| bad("resources must hold a policy"))?;
            for p in resources {
                let kind = ["rotation", "dualAuthDelete"]
                    .into_iter()
                    .find(|k| p[*k].is_object())
                    .ok_or_else(|| unsupported("this key policy"))?;
                if kind == "rotation" {
                    check_rotation(&p[kind])?;
                } else if p[kind]["enabled"] == true {
                    return Err(unsupported("dual authorization delete"));
                }
                let old = policies.iter().position(|x| x[kind].is_object());
                let mut v = match old {
                    Some(i) => policies.remove(i),
                    None => {
                        let pid = self.records.uuid();
                        json!({"id": pid, "type": POLICY_TYPE, "createdBy": r.ctx.principal.id,
                            "creationDate": now,
                            "crn": format!("{}:policy:{pid}", key["crn"].as_str().unwrap_or_default())})
                    }
                };
                v[kind] = p[kind].clone();
                v["updatedBy"] = json!(r.ctx.principal.id);
                v["lastUpdateDate"] = json!(now);
                policies.push(v);
            }
            self.records.modify(r.ctx, &KEY, &kid, |k| {
                k["_policies"] = json!(policies);
                Ok(())
            })?;
        }
        let shown = policies
            .into_iter()
            .filter(|p| wanted.is_none_or(|w| p[w].is_object()))
            .collect();
        Ok(OpOutput::json(collection(POLICY_TYPE, shown)))
    }

    pub(crate) fn instance_policy(&self, r: &Req, op: &str) -> Result<OpOutput, CloudError> {
        let guid = r.guid();
        let wanted = r.input.query("policy");
        if wanted.is_some_and(|w| !INSTANCE_POLICIES.contains(&w)) {
            return Err(unsupported("this instance policy"));
        }
        if op == "put_instance_policy" {
            let now = self.records.now();
            let resources = r.input.body["resources"]
                .as_array()
                .filter(|a| !a.is_empty())
                .ok_or_else(|| bad("resources must hold a policy"))?;
            for p in resources {
                let kind = p["policy_type"]
                    .as_str()
                    .filter(|t| INSTANCE_POLICIES.contains(t))
                    .ok_or_else(|| unsupported("this instance policy"))?;
                let data = &p["policy_data"];
                if kind == "rotation" && data["enabled"] == true {
                    check_rotation(&data["attributes"])?;
                }
                if kind == "dualAuthDelete" && data["enabled"] == true {
                    return Err(unsupported("dual authorization delete"));
                }
                let v = json!({"policy_type": kind, "policy_data": data,
                    "createdBy": r.ctx.principal.id, "creationDate": now,
                    "updatedBy": r.ctx.principal.id, "lastUpdated": now, "_instance": guid});
                self.records
                    .put(r.ctx, &POLICY, &format!("{guid}/{kind}"), &v)?;
            }
            return Ok(OpOutput::empty(204));
        }
        let shown = self
            .records
            .children(r.ctx, &POLICY, "_instance", guid)
            .iter()
            .filter(|p| wanted.is_none_or(|w| p["policy_type"] == w))
            .map(crate::view)
            .collect();
        Ok(OpOutput::json(collection(POLICY_TYPE, shown)))
    }
}
