//! Customer managed permissions and the tags of shares and permissions.

use crate::{add_tags, error, invalid, listing, location, strings, tag_list, text, Ram};
use mcle_sdk::{CloudError, RequestContext};
use serde_json::{json, Value};

/// A permission without its policy, as listings show it.
fn summary(p: &Value) -> Value {
    let mut out = p["view"].clone();
    out["version"] = json!("1");
    out["tags"] = tag_list(&p["tags"]);
    out
}

impl Ram {
    pub(crate) fn own_permission(
        &self,
        ctx: &RequestContext,
        arn: &str,
    ) -> Result<Value, CloudError> {
        if arn.starts_with("arn:aws:ram::aws:permission/") {
            return Err(invalid("MCLE does not provide AWS managed permissions"));
        }
        let (account, _) = location(ctx);
        let name = arn.rsplit('/').next().unwrap_or_default();
        self.get(ctx, "permission", &format!("{account}/{name}"))
            .filter(|p| p["view"]["arn"] == arn)
            .ok_or_else(|| error("UnknownResourceException", format!("{arn} does not exist")))
    }

    fn save_permission(&self, ctx: &RequestContext, p: &Value) -> Result<(), CloudError> {
        let (account, _) = location(ctx);
        let id = format!("{account}/{}", text(&p["view"]["name"]));
        self.put(ctx, "permission", &id, p)
    }

    pub(crate) fn permission_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        b: &Value,
    ) -> Option<Result<Value, CloudError>> {
        Some(match op {
            "CreatePermission" => self.create_permission(ctx, b),
            "GetPermission" => self.get_permission(ctx, b),
            "DeletePermission" => self.delete_permission(ctx, b),
            "ListPermissions" => self.list_permissions(ctx, b),
            "ListResourceSharePermissions" => self.list_share_permissions(ctx, b),
            "TagResource" | "UntagResource" => self.retag(ctx, op, b),
            _ => return None,
        })
    }

    fn create_permission(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let (account, _) = location(ctx);
        let name = text(&b["name"]);
        if name.is_empty()
            || name.len() > 36
            || !name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "_.-".contains(c))
        {
            return Err(invalid(
                "name is 1 to 36 letters, digits, dots, dashes or underscores",
            ));
        }
        let kind = text(&b["resourceType"]);
        if !kind.contains(':') {
            return Err(invalid("resourceType is written service:Type"));
        }
        if !b["permissionTemplateParameters"].is_null() {
            return Err(invalid(
                "MCLE does not support permissionTemplateParameters",
            ));
        }
        let policy = text(&b["policyTemplate"]);
        let parsed: Option<Value> = serde_json::from_str(policy).ok();
        let shaped = parsed.is_some_and(|p| p["Effect"] == "Allow" && !p["Action"].is_null());
        if !shaped {
            return Err(error(
                "MalformedPolicyTemplateException",
                "policyTemplate is a JSON object with Effect Allow and Action",
            ));
        }
        if self
            .get(ctx, "permission", &format!("{account}/{name}"))
            .is_some()
        {
            return Err(error(
                "PermissionAlreadyExistsException",
                format!("the permission {name} already exists"),
            ));
        }
        let now = self.now();
        let mut p = json!({
            "view": {
                "arn": self.arn(ctx, &format!("permission/{name}")), "name": name,
                "resourceType": kind, "defaultVersion": true, "status": "ATTACHABLE",
                "isResourceTypeDefault": false, "permissionType": "CUSTOMER_MANAGED",
                "featureSet": "STANDARD", "creationTime": now, "lastUpdatedTime": now,
            },
            "policy": policy, "tags": {},
        });
        add_tags(&mut p["tags"], &b["tags"])?;
        self.save_permission(ctx, &p)?;
        Ok(json!({ "permission": summary(&p) }))
    }

    fn get_permission(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let p = self.own_permission(ctx, text(&b["permissionArn"]))?;
        if !b["permissionVersion"].is_null() && b["permissionVersion"] != 1 {
            return Err(error(
                "UnknownResourceException",
                "the permission has one version",
            ));
        }
        let mut out = summary(&p);
        out["permission"] = p["policy"].clone();
        Ok(json!({ "permission": out }))
    }

    fn delete_permission(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let arn = text(&b["permissionArn"]);
        let p = self.own_permission(ctx, arn)?;
        if self.uses_of(ctx, arn) > 0 {
            return Err(error(
                "OperationNotPermittedException",
                "the permission is used by resource shares",
            ));
        }
        let (account, _) = location(ctx);
        let id = format!("{account}/{}", text(&p["view"]["name"]));
        self.delete(ctx, "permission", &id);
        Ok(json!({ "returnValue": true, "permissionStatus": "DELETED" }))
    }

    fn list_permissions(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let prefix = self.arn(ctx, "permission/");
        let wanted = b["resourceType"].as_str();
        let mut items = Vec::new();
        for p in self.all(ctx, "permission") {
            let arn = text(&p["view"]["arn"]).to_string();
            let listed = arn.starts_with(&prefix)
                && wanted.is_none_or(|w| w.eq_ignore_ascii_case(text(&p["view"]["resourceType"])))
                && b["permissionType"] != "AWS_MANAGED"
                && b["resourceOwner"] != "OTHER-ACCOUNTS"
                && (b["permissionStatus"].is_null() || b["permissionStatus"] == "ATTACHABLE");
            if listed {
                items.push((arn, summary(&p)));
            }
        }
        listing(b, "permissions", items)
    }

    fn list_share_permissions(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let mut items = Vec::new();
        for arn in self.share_permissions(ctx, &b["resourceShareArn"])? {
            let p = self.own_permission(ctx, &arn)?;
            items.push((arn, summary(&p)));
        }
        listing(b, "permissions", items)
    }

    fn retag(&self, ctx: &RequestContext, op: &str, b: &Value) -> Result<Value, CloudError> {
        let change = |tags: &mut Value| match op {
            "TagResource" => add_tags(tags, &b["tags"]),
            _ => {
                if let Some(map) = tags.as_object_mut() {
                    for k in strings(&b["tagKeys"]) {
                        map.remove(k);
                    }
                }
                Ok(())
            }
        };
        let share = &b["resourceShareArn"];
        let arn = if share.is_null() {
            &b["resourceArn"]
        } else {
            share
        };
        if text(arn).contains(":permission/") {
            let mut p = self.own_permission(ctx, text(arn))?;
            change(&mut p["tags"])?;
            self.save_permission(ctx, &p)?;
        } else {
            self.retag_share(ctx, arn, change)?;
        }
        Ok(json!({}))
    }
}
