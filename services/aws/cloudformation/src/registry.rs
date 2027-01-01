//! The type registry: registrations, versions and their default. The handler package is not
//! read, so a registered type cannot be used in a template.

use crate::api::{self, coded, invalid, page, required, str_of, Request};
use mcle_sdk::{CloudError, Scope, Store};
use serde_json::{json, Value};
use std::sync::{Mutex, PoisonError};
use time::format_description::well_known::Rfc3339;

const TYPES: &str = "cloudformation-types";
const REGISTRATIONS: &str = "cloudformation-type-registrations";

static TURN: Mutex<()> = Mutex::new(());

fn type_not_found() -> CloudError {
    coded(
        "TypeNotFoundException",
        "The type does not exist in this account and region",
        404,
    )
}

fn registry_error(message: impl Into<String>) -> CloudError {
    coded("CFNRegistryException", message, 400)
}

fn check_kind(kind: &str, name: &str) -> Result<(), CloudError> {
    let parts: Vec<&str> = name.split("::").collect();
    let length = if kind == "MODULE" { 4 } else { 3 };
    let named = parts.len() == length
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_alphanumeric()))
        && (kind != "MODULE" || parts[3] == "MODULE");
    if !matches!(kind, "RESOURCE" | "MODULE" | "HOOK") {
        return Err(registry_error("Type must be RESOURCE, MODULE or HOOK"));
    }
    if !named || parts[0] == "AWS" {
        return Err(registry_error(format!("Invalid type name: {name}")));
    }
    Ok(())
}

impl Request<'_> {
    fn region_prefix(&self) -> (String, String, String) {
        let (account, region) = match &self.ctx.scope {
            Scope::Aws { account, region } => (account.clone(), region.clone()),
            _ => ("000000000000".into(), "us-east-1".into()),
        };
        let prefix = format!("{account}/{region}/");
        (account, region, prefix)
    }

    fn store(&self, name: &'static str) -> Store<Value> {
        Store::new(self.host.state.clone(), name)
    }

    fn put(&self, store: &'static str, id: &str, v: &Value) -> Result<(), CloudError> {
        let (_, _, prefix) = self.region_prefix();
        self.store(store)
            .put(&self.ctx.sandbox, &format!("{prefix}{id}"), v)
            .map_err(|e| CloudError::internal(e.to_string()))
    }

    fn registered(&self) -> Vec<Value> {
        let (_, _, prefix) = self.region_prefix();
        let mut all: Vec<Value> = self
            .store(TYPES)
            .list(&self.ctx.sandbox, &prefix)
            .into_iter()
            .map(|(_, v)| v)
            .collect();
        all.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
        all
    }

    /// The type the request names by `Arn`, or by `Type` and `TypeName`, and the version it
    /// names, if any.
    fn named_type(&self) -> Result<(Value, Option<String>), CloudError> {
        if str_of(&self.body, "PublicVersionNumber").is_some()
            || str_of(&self.body, "PublisherId").is_some()
        {
            return Err(registry_error("MCLE has no public type registry"));
        }
        let given = str_of(&self.body, "VersionId").map(str::to_string);
        if let Some(arn) = str_of(&self.body, "Arn") {
            let found = self.registered().into_iter().find_map(|t| {
                let base = t["arn"].as_str()?;
                let rest = arn.strip_prefix(base)?;
                match rest.strip_prefix('/') {
                    Some(version) => Some((t, Some(version.to_string()))),
                    None => rest.is_empty().then(|| (t, given.clone())),
                }
            });
            return found.ok_or_else(type_not_found);
        }
        let kind = required(&self.body, "Type")?;
        let name = required(&self.body, "TypeName")?;
        self.registered()
            .into_iter()
            .find(|t| t["kind"] == kind && t["name"] == name)
            .map(|t| (t, given))
            .ok_or_else(type_not_found)
    }

    fn versions(t: &Value) -> Vec<Value> {
        t["versions"].as_array().cloned().unwrap_or_default()
    }

    pub fn register_type(&self) -> Result<Value, CloudError> {
        api::accept(
            &self.body,
            &[
                "Type",
                "TypeName",
                "SchemaHandlerPackage",
                "LoggingConfig",
                "ExecutionRoleArn",
                "ClientRequestToken",
            ],
        )?;
        let kind = str_of(&self.body, "Type").unwrap_or("RESOURCE");
        let name = required(&self.body, "TypeName")?;
        check_kind(kind, name)?;
        let package = required(&self.body, "SchemaHandlerPackage")?;
        if !package.starts_with("s3://") {
            return Err(registry_error("SchemaHandlerPackage must be an s3:// URL"));
        }
        let (account, region, _) = self.region_prefix();
        let slug = name.replace("::", "-");
        let arn = format!(
            "arn:aws:cloudformation:{region}:{account}:type/{}/{slug}",
            kind.to_ascii_lowercase()
        );
        let now = self.host.clock.now().format(&Rfc3339).unwrap_or_default();
        let _turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
        let mut t = self
            .registered()
            .into_iter()
            .find(|t| t["kind"] == kind && t["name"] == name)
            .unwrap_or_else(|| {
                json!({"kind": kind, "name": name, "arn": arn, "next": 1,
                       "default": "00000001", "versions": []})
            });
        let number = t["next"].as_u64().unwrap_or(1);
        let version = format!("{number:08}");
        let mut versions = Self::versions(&t);
        if versions.is_empty() {
            t["default"] = json!(version);
        }
        versions.push(json!({
            "id": version, "created": now, "package": package,
            "executionRole": self.body["ExecutionRoleArn"], "logging": self.body["LoggingConfig"],
        }));
        t["versions"] = json!(versions);
        t["next"] = json!(number + 1);
        t["updated"] = json!(now);
        self.put(TYPES, &format!("{kind}/{name}"), &t)?;
        let token = self.host.ids.uuid().to_string();
        let registration = json!({
            "token": token, "kind": kind, "name": name, "arn": arn,
            "version": format!("{arn}/{version}"),
        });
        self.put(REGISTRATIONS, &token, &registration)?;
        Ok(json!({ "RegistrationToken": token }))
    }

    pub fn describe_type_registration(&self) -> Result<Value, CloudError> {
        let token = required(&self.body, "RegistrationToken")?;
        let (_, _, prefix) = self.region_prefix();
        let r = self
            .store(REGISTRATIONS)
            .get(&self.ctx.sandbox, &format!("{prefix}{token}"))
            .ok_or_else(|| registry_error("The registration token does not exist"))?;
        Ok(json!({
            "ProgressStatus": "COMPLETE", "Description": "Deployment is currently in COMPLETE",
            "TypeArn": r["arn"], "TypeVersionArn": r["version"],
        }))
    }

    pub fn list_type_registrations(&self) -> Result<Value, CloudError> {
        // Every registration here has completed by the time it is listed.
        let status = str_of(&self.body, "RegistrationStatusFilter").unwrap_or("IN_PROGRESS");
        let (_, _, prefix) = self.region_prefix();
        let arn = str_of(&self.body, "TypeArn");
        let kind = str_of(&self.body, "Type");
        let name = str_of(&self.body, "TypeName");
        let tokens: Vec<Value> = self
            .store(REGISTRATIONS)
            .list(&self.ctx.sandbox, &prefix)
            .into_iter()
            .map(|(_, v)| v)
            .filter(|_| status == "COMPLETE")
            .filter(|r| arn.is_none_or(|a| r["arn"] == a))
            .filter(|r| kind.is_none_or(|k| r["kind"] == k))
            .filter(|r| name.is_none_or(|n| r["name"] == n))
            .map(|r| r["token"].clone())
            .collect();
        Ok(page(tokens, &self.body, "RegistrationTokenList"))
    }

    pub fn describe_type(&self) -> Result<Value, CloudError> {
        let (t, version) = self.named_type()?;
        let default = t["default"].as_str().unwrap_or_default().to_string();
        let version = version.unwrap_or_else(|| default.clone());
        let v = Self::versions(&t)
            .into_iter()
            .find(|v| v["id"] == version.as_str())
            .ok_or_else(type_not_found)?;
        let arn = t["arn"].as_str().unwrap_or_default();
        let mut out = json!({
            "Arn": format!("{arn}/{version}"), "Type": t["kind"], "TypeName": t["name"],
            "DefaultVersionId": default, "IsDefaultVersion": version == default,
            "Visibility": "PRIVATE", "DeprecatedStatus": "LIVE",
            "LastUpdated": t["updated"], "TimeCreated": v["created"],
        });
        if !v["executionRole"].is_null() {
            out["ExecutionRoleArn"] = v["executionRole"].clone();
        }
        if !v["logging"].is_null() {
            out["LoggingConfig"] = v["logging"].clone();
        }
        Ok(out)
    }

    pub fn list_types(&self) -> Result<Value, CloudError> {
        if self.body["Filters"]["PublisherId"].is_string()
            || self.body["Filters"]["Category"].is_string()
        {
            return Err(invalid("MCLE filters types by TypeNamePrefix only"));
        }
        // AWS lists public types unless asked for private ones; MCLE has no public registry.
        let private = str_of(&self.body, "Visibility") == Some("PRIVATE");
        let live = str_of(&self.body, "DeprecatedStatus") != Some("DEPRECATED");
        let kind = str_of(&self.body, "Type");
        let prefix = self.body["Filters"]["TypeNamePrefix"]
            .as_str()
            .unwrap_or_default();
        let summaries: Vec<Value> = self
            .registered()
            .into_iter()
            .filter(|t| private && live && kind.is_none_or(|k| t["kind"] == k))
            .filter(|t| t["name"].as_str().is_some_and(|n| n.starts_with(prefix)))
            .map(|t| {
                json!({
                    "Type": t["kind"], "TypeName": t["name"], "TypeArn": t["arn"],
                    "DefaultVersionId": t["default"], "LastUpdated": t["updated"],
                })
            })
            .collect();
        Ok(page(summaries, &self.body, "TypeSummaries"))
    }

    pub fn list_type_versions(&self) -> Result<Value, CloudError> {
        let (t, _) = self.named_type()?;
        let live = str_of(&self.body, "DeprecatedStatus") != Some("DEPRECATED");
        let arn = t["arn"].as_str().unwrap_or_default();
        let versions: Vec<Value> = Self::versions(&t)
            .into_iter()
            .filter(|_| live)
            .map(|v| {
                let id = v["id"].as_str().unwrap_or_default();
                json!({
                    "Type": t["kind"], "TypeName": t["name"], "VersionId": id,
                    "IsDefaultVersion": t["default"] == id, "Arn": format!("{arn}/{id}"),
                    "TimeCreated": v["created"],
                })
            })
            .collect();
        Ok(page(versions, &self.body, "TypeVersionSummaries"))
    }

    pub fn set_type_default_version(&self) -> Result<Value, CloudError> {
        let _turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
        let (mut t, version) = self.named_type()?;
        let version = version.ok_or_else(|| registry_error("A VersionId is required"))?;
        if !Self::versions(&t)
            .iter()
            .any(|v| v["id"] == version.as_str())
        {
            return Err(type_not_found());
        }
        t["default"] = json!(version);
        let id = format!(
            "{}/{}",
            t["kind"].as_str().unwrap_or_default(),
            t["name"].as_str().unwrap_or_default()
        );
        self.put(TYPES, &id, &t)?;
        Ok(json!({}))
    }

    pub fn deregister_type(&self) -> Result<Value, CloudError> {
        let _turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
        let (mut t, version) = self.named_type()?;
        let mut versions = Self::versions(&t);
        if let Some(version) = &version {
            let at = versions
                .iter()
                .position(|v| v["id"] == version.as_str())
                .ok_or_else(type_not_found)?;
            if t["default"] == version.as_str() && versions.len() > 1 {
                return Err(registry_error(
                    "The default version cannot be deregistered while other versions exist",
                ));
            }
            versions.remove(at);
        } else if versions.len() > 1 {
            return Err(registry_error(
                "Deregister the other versions first, or name a version",
            ));
        } else {
            versions.clear();
        }
        let id = format!(
            "{}/{}",
            t["kind"].as_str().unwrap_or_default(),
            t["name"].as_str().unwrap_or_default()
        );
        if versions.is_empty() {
            let (_, _, prefix) = self.region_prefix();
            self.store(TYPES)
                .delete(&self.ctx.sandbox, &format!("{prefix}{id}"));
        } else {
            t["versions"] = json!(versions);
            self.put(TYPES, &id, &t)?;
        }
        Ok(json!({}))
    }
}
