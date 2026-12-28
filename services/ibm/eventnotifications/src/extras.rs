//! Templates, integrations and SMTP configurations. No mail is sent and no domain is verified,
//! so SMTP records stay `PENDING`.

use crate::{bad, view, EventNotifications};
use mcle_cloud_ibm::records::{conflict, Kind};
use mcle_sdk::{CloudError, OpInput, OpOutput, RequestContext};
use serde_json::{json, Value};

static TEMPLATE: Kind = Kind::new("en.template", "Template");
static INTEGRATION: Kind = Kind::new("en.integration", "Integration");
static SMTP: Kind = Kind::new("en.smtp_config", "SMTP configuration");
static SMTP_USER: Kind = Kind::new("en.smtp_user", "SMTP user");

fn page(input: &OpInput, name: &str, items: Vec<Value>) -> OpOutput {
    let n = |k: &str, d: usize| input.query(k).and_then(|v| v.parse().ok()).unwrap_or(d);
    let (offset, limit) = (n("offset", 0), n("limit", 10));
    let search = input.query("search");
    let items: Vec<Value> = items
        .into_iter()
        .filter(|i| search.is_none_or(|s| i["name"].as_str().is_some_and(|n| n.contains(s))))
        .collect();
    let total = items.len();
    let shown: Vec<Value> = items.into_iter().skip(offset).take(limit).collect();
    OpOutput::json(json!({"total_count": total, "offset": offset, "limit": limit, name: shown}))
}

fn required<'a>(v: &'a Value, path: &str) -> Result<&'a str, CloudError> {
    path.split('.')
        .try_fold(v, |v, k| v.get(k))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| bad(format!("{path} is required")))
}

impl EventNotifications {
    pub(crate) fn extras(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        guid: &str,
        op: &str,
    ) -> Result<OpOutput, CloudError> {
        let body = &input.body;
        let id = input.param("id").unwrap_or_default();
        let key = format!("{guid}/{id}");
        let all = |kind| self.records.children(ctx, kind, "/_instance", guid);
        let found = |kind: &'static Kind| self.records.get(ctx, kind, &key);
        let now = || self.records.now();
        let taken = |kind: &'static Kind, name: &str, except: &str| {
            if all(kind)
                .iter()
                .any(|x| x["name"] == name && x["id"] != except)
            {
                Err(conflict(format!(
                    "A {} named {name} already exists",
                    kind.noun
                )))
            } else {
                Ok(())
            }
        };
        let create = |kind: &'static Kind, mut v: Value| {
            let id = v["id"].as_str().unwrap_or_default().to_string();
            v["_instance"] = json!(guid);
            self.records
                .create(ctx, kind, &format!("{guid}/{id}"), v.clone())?;
            Ok::<Value, CloudError>(view(&v))
        };
        match op {
            "create_template" | "replace_template" => {
                let replace = op == "replace_template";
                let current = if replace {
                    Some(found(&TEMPLATE)?)
                } else {
                    None
                };
                let pick = |k: &str| {
                    body.get(k)
                        .filter(|v| !v.is_null())
                        .or_else(|| current.as_ref().map(|c| &c[k]))
                        .cloned()
                        .unwrap_or(Value::Null)
                };
                let mut v = json!({"name": pick("name"), "type": pick("type"),
                    "params": pick("params"), "description": pick("description")});
                let name = required(&v, "name")?.to_string();
                let kind = required(&v, "type")?.to_string();
                if !kind.ends_with(".notification") && !kind.ends_with(".invitation") {
                    return Err(bad("type must end in .notification or .invitation"));
                }
                required(&v, "params.body")?;
                if kind.starts_with("smtp") {
                    required(&v, "params.subject")?;
                }
                taken(&TEMPLATE, &name, id)?;
                if v["description"].is_null() {
                    v["description"] = json!("");
                }
                v["subscription_count"] = json!(0);
                v["subscription_names"] = json!([]);
                v["updated_at"] = json!(now());
                match current {
                    Some(c) => {
                        v["id"] = c["id"].clone();
                        v["created_at"] = c["created_at"].clone();
                        v["_instance"] = json!(guid);
                        self.records.put(ctx, &TEMPLATE, &key, &v)?;
                        Ok(OpOutput::json(view(&v)))
                    }
                    None => {
                        v["id"] = json!(self.records.uuid());
                        v["created_at"] = v["updated_at"].clone();
                        Ok(OpOutput::json_status(201, create(&TEMPLATE, v)?))
                    }
                }
            }
            "list_templates" => Ok(page(
                input,
                "templates",
                all(&TEMPLATE).iter().map(view).collect(),
            )),
            "get_template" => Ok(OpOutput::json(view(&found(&TEMPLATE)?))),
            "delete_template" => {
                found(&TEMPLATE)?;
                self.records.delete(ctx, &TEMPLATE, &key)?;
                Ok(OpOutput::empty(204))
            }
            "create_integration" => {
                let kind = required(body, "type")?;
                let crn = required(body, "metadata.crn")?;
                required(body, "metadata.endpoint")?;
                let t = now();
                let v = json!({"id": self.records.uuid(), "type": kind,
                    "metadata": body["metadata"], "created_at": t, "updated_at": t});
                if all(&INTEGRATION).iter().any(|i| i["type"] == kind) {
                    return Err(conflict(format!(
                        "An integration of type {kind} already exists: {crn}"
                    )));
                }
                Ok(OpOutput::json_status(201, create(&INTEGRATION, v)?))
            }
            "list_integrations" => Ok(page(
                input,
                "integrations",
                all(&INTEGRATION).iter().map(view).collect(),
            )),
            "get_integration" => Ok(OpOutput::json(view(&found(&INTEGRATION)?))),
            "replace_integration" => {
                found(&INTEGRATION)?;
                required(body, "metadata.crn")?;
                required(body, "metadata.endpoint")?;
                let t = now();
                let (v, ()) = self.records.modify(ctx, &INTEGRATION, &key, |v| {
                    v["metadata"] = body["metadata"].clone();
                    v["updated_at"] = json!(t);
                    Ok(())
                })?;
                Ok(OpOutput::json(view(&v)))
            }
            "create_smtp_configuration" => {
                let name = required(body, "name")?;
                let domain = required(body, "domain")?;
                taken(&SMTP, name, "")?;
                let t = now();
                let token = self.host.ids.hex(32);
                let v = json!({"id": self.records.uuid(), "name": name, "domain": domain,
                "domain_id": self.records.uuid(),
                "description": body["description"].as_str().unwrap_or_default(),
                "created_at": t, "updated_at": t,
                "config": {
                    "dkim": {"txt_name": format!("mcle._domainkey.{domain}"),
                        "txt_value": format!("v=DKIM1; k=rsa; p={token}"),
                        "verification": "PENDING"},
                    "spf": {"txt_name": domain,
                        "txt_value": "v=spf1 include:event-notifications.cloud.ibm.com ~all",
                        "verification": "PENDING"},
                    "en_authorization": {"verification": "PENDING"},
                }});
                Ok(OpOutput::json_status(201, create(&SMTP, v)?))
            }
            "list_smtp_configurations" => Ok(page(
                input,
                "smtp_configurations",
                all(&SMTP).iter().map(view).collect(),
            )),
            "get_smtp_configuration" => Ok(OpOutput::json(view(&found(&SMTP)?))),
            "update_smtp_configuration" => {
                found(&SMTP)?;
                if let Some(n) = body["name"].as_str() {
                    taken(&SMTP, n, id)?;
                }
                let t = now();
                let (v, ()) = self.records.modify(ctx, &SMTP, &key, |v| {
                    for k in ["name", "description"] {
                        if body[k].is_string() {
                            v[k] = body[k].clone();
                        }
                    }
                    v["updated_at"] = json!(t);
                    Ok(())
                })?;
                Ok(OpOutput::json(view(&v)))
            }
            "delete_smtp_configuration" => {
                found(&SMTP)?;
                for u in all(&SMTP_USER) {
                    if u["smtp_config_id"] == id {
                        let user = u["id"].as_str().unwrap_or_default();
                        self.records
                            .delete(ctx, &SMTP_USER, &format!("{guid}/{user}"))?;
                    }
                }
                self.records.delete(ctx, &SMTP, &key)?;
                Ok(OpOutput::empty(204))
            }
            _ => self.smtp_user(ctx, input, guid, op),
        }
    }

    fn smtp_user(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        guid: &str,
        op: &str,
    ) -> Result<OpOutput, CloudError> {
        let id = input.param("id").unwrap_or_default();
        let config = self.records.get(ctx, &SMTP, &format!("{guid}/{id}"))?;
        let user = input.param("user_id").unwrap_or_default();
        let key = format!("{guid}/{user}");
        let found = || {
            self.records
                .find(ctx, &SMTP_USER, &key)
                .filter(|u| u["smtp_config_id"] == id)
                .ok_or_else(|| mcle_cloud_ibm::access::not_found("SMTP user", user))
        };
        match op {
            "create_smtp_user" => {
                let uid = self.records.uuid();
                let t = self.records.now();
                let mut v = json!({"id": uid, "smtp_config_id": id, "domain": config["domain"],
                    "username": format!("mcle.{}", &self.host.ids.hex(16)),
                    "description": input.body["description"].as_str().unwrap_or_default(),
                    "created_at": t, "updated_at": t, "_instance": guid});
                self.records
                    .create(ctx, &SMTP_USER, &format!("{guid}/{uid}"), v.clone())?;
                // The password is returned once and not kept: there is no server to use it on.
                v["password"] = json!(self.host.ids.hex(32));
                Ok(OpOutput::json_status(201, view(&v)))
            }
            "list_smtp_users" => {
                let users = self
                    .records
                    .children(ctx, &SMTP_USER, "/_instance", guid)
                    .iter()
                    .filter(|u| u["smtp_config_id"] == id)
                    .map(view)
                    .collect();
                Ok(page(input, "users", users))
            }
            "get_smtp_user" => Ok(OpOutput::json(view(&found()?))),
            "update_smtp_user" => {
                found()?;
                let t = self.records.now();
                let (v, ()) = self.records.modify(ctx, &SMTP_USER, &key, |v| {
                    if input.body["description"].is_string() {
                        v["description"] = input.body["description"].clone();
                    }
                    v["updated_at"] = json!(t);
                    Ok(())
                })?;
                Ok(OpOutput::json(view(&v)))
            }
            "delete_smtp_user" => {
                found()?;
                self.records.delete(ctx, &SMTP_USER, &key)?;
                Ok(OpOutput::empty(204))
            }
            _ => Err(CloudError::not_implemented("eventnotifications", op)),
        }
    }
}
