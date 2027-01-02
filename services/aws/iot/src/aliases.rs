//! Role aliases and job templates.

use crate::common::{
    all, check_name, compact, conflict, exists, invalid, load, page, save, Req, R,
};
use crate::Iot;
use serde_json::{json, Value};

/// A job template's members are those of a job that MCLE can honour: its document and text.
const TEMPLATE_REFUSED: [&str; 8] = [
    "abortConfig",
    "documentSource",
    "jobExecutionsRetryConfig",
    "jobExecutionsRolloutConfig",
    "maintenanceWindows",
    "presignedUrlConfig",
    "timeoutConfig",
    "destinationPackageVersions",
];

fn duration(req: &Req) -> R<Option<i64>> {
    match req.number("credentialDurationSeconds")? {
        Some(n) if !(900..=43_200).contains(&n) => Err(invalid(
            "credentialDurationSeconds must be between 900 and 43200",
        )),
        n => Ok(n),
    }
}

impl Iot {
    fn create_alias(&self, req: &Req) -> R<Value> {
        let name = req.required("roleAlias")?;
        check_name("roleAlias", &name, 128, "=,@")?;
        let role = req.required("roleArn")?;
        let seconds = duration(req)?.unwrap_or(3600);
        if self
            .aliases
            .get(&req.ctx.sandbox, &req.key(&name))
            .is_some()
        {
            return Err(exists(format!("Role alias {name} already exists")));
        }
        let arn = req.arn(&format!("rolealias/{name}"));
        self.set_tags(req, &arn, &req.body()["tags"])?;
        let now = self.now();
        let record = json!({ "role": role, "seconds": seconds, "created": now, "modified": now });
        save(&self.aliases, req, &name, &record)?;
        Ok(json!({ "roleAlias": name, "roleAliasArn": arn }))
    }

    fn describe_alias(&self, req: &Req) -> R<Value> {
        let name = req.required("roleAlias")?;
        let a = load(&self.aliases, req, &name, "Role alias")?;
        Ok(json!({ "roleAliasDescription": {
            "roleAlias": name,
            "roleAliasArn": req.arn(&format!("rolealias/{name}")),
            "roleArn": a["role"],
            "owner": req.account,
            "credentialDurationSeconds": a["seconds"],
            "creationDate": a["created"],
            "lastModifiedDate": a["modified"],
        }}))
    }

    fn update_alias(&self, req: &Req) -> R<Value> {
        let name = req.required("roleAlias")?;
        let mut a = load(&self.aliases, req, &name, "Role alias")?;
        if let Some(role) = req.arg("roleArn") {
            a["role"] = json!(role);
        }
        if let Some(seconds) = duration(req)? {
            a["seconds"] = json!(seconds);
        }
        a["modified"] = json!(self.now());
        save(&self.aliases, req, &name, &a)?;
        Ok(json!({ "roleAlias": name, "roleAliasArn": req.arn(&format!("rolealias/{name}")) }))
    }

    fn delete_alias(&self, req: &Req) -> R<Value> {
        let name = req.required("roleAlias")?;
        load(&self.aliases, req, &name, "Role alias")?;
        self.aliases.delete(&req.ctx.sandbox, &req.key(&name));
        self.drop_tags(req, &req.arn(&format!("rolealias/{name}")));
        Ok(json!({}))
    }

    fn list_aliases(&self, req: &Req) -> R<Value> {
        let mut names: Vec<String> = all(&self.aliases, req)
            .into_iter()
            .map(|(n, _)| n)
            .collect();
        if req.input.query("isAscendingOrder") != Some("true") {
            names.reverse();
        }
        let items = names.into_iter().map(Value::String).collect();
        page(req, "roleAliases", items, true)
    }

    fn create_template(&self, req: &Req) -> R<Value> {
        let id = req.required("jobTemplateId")?;
        check_name("jobTemplateId", &id, 64, "")?;
        let description = req.required("description")?;
        let body = req.body();
        if let Some(k) = TEMPLATE_REFUSED.iter().find(|k| !body[**k].is_null()) {
            return Err(invalid(format!(
                "MCLE does not support {k} on job templates"
            )));
        }
        let document = match (body["document"].as_str(), body["jobArn"].as_str()) {
            (Some(d), None) => {
                if serde_json::from_str::<Value>(d).is_err() || d.len() > 32_768 {
                    return Err(invalid("document must be JSON of at most 32 KB"));
                }
                d.to_string()
            }
            (None, Some(arn)) => {
                let job = arn
                    .strip_prefix(&req.arn("job/"))
                    .ok_or_else(|| invalid("jobArn is not a job of this account and region"))?;
                let job = load(&self.jobs, req, job, "Job")?;
                job["document"].as_str().unwrap_or_default().to_string()
            }
            _ => return Err(invalid("give exactly one of document and jobArn")),
        };
        if self
            .templates
            .get(&req.ctx.sandbox, &req.key(&id))
            .is_some()
        {
            return Err(conflict(
                "ConflictException",
                format!("Job template {id} already exists"),
            ));
        }
        let arn = req.arn(&format!("jobtemplate/{id}"));
        self.set_tags(req, &arn, &body["tags"])?;
        let record =
            json!({ "document": document, "description": description, "created": self.now() });
        save(&self.templates, req, &id, &record)?;
        Ok(json!({ "jobTemplateId": id, "jobTemplateArn": arn }))
    }

    fn template_view(req: &Req, id: &str, t: &Value) -> Value {
        compact(json!({
            "jobTemplateId": id,
            "jobTemplateArn": req.arn(&format!("jobtemplate/{id}")),
            "description": t["description"],
            "document": t["document"],
            "createdAt": t["created"],
        }))
    }

    /// The document of the template with `arn`.
    pub(crate) fn template_document(&self, req: &Req, arn: &str) -> R<String> {
        let id = arn.strip_prefix(&req.arn("jobtemplate/")).ok_or_else(|| {
            invalid("jobTemplateArn is not a template of this account; managed templates are not provided")
        })?;
        let t = load(&self.templates, req, id, "Job template")?;
        Ok(t["document"].as_str().unwrap_or_default().to_string())
    }

    pub(crate) fn aliases_op(&self, req: &Req, op: &str) -> Option<R<Value>> {
        Some(match op {
            "CreateRoleAlias" => self.create_alias(req),
            "DescribeRoleAlias" => self.describe_alias(req),
            "UpdateRoleAlias" => self.update_alias(req),
            "DeleteRoleAlias" => self.delete_alias(req),
            "ListRoleAliases" => self.list_aliases(req),
            "CreateJobTemplate" => self.create_template(req),
            "DescribeJobTemplate" => req.required("jobTemplateId").and_then(|id| {
                let t = load(&self.templates, req, &id, "Job template")?;
                Ok(Self::template_view(req, &id, &t))
            }),
            "ListJobTemplates" => {
                let items = all(&self.templates, req)
                    .into_iter()
                    .map(|(id, t)| {
                        let mut view = Self::template_view(req, &id, &t);
                        if let Some(o) = view.as_object_mut() {
                            o.remove("document");
                        }
                        view
                    })
                    .collect();
                page(req, "jobTemplates", items, false)
            }
            "DeleteJobTemplate" => req.required("jobTemplateId").and_then(|id| {
                load(&self.templates, req, &id, "Job template")?;
                self.templates.delete(&req.ctx.sandbox, &req.key(&id));
                self.drop_tags(req, &req.arn(&format!("jobtemplate/{id}")));
                Ok(json!({}))
            }),
            _ => return None,
        })
    }
}
