//! What the directory engine does not keep about a user: devices and the choice of second factor.

use crate::{cognito_error, invalid, not_found, only, pools, required, Cognito, Result};
use mcle_engine_directory::{Pool, User};
use mcle_sdk::{RequestContext, Store};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Extra {
    #[serde(default)]
    pub devices: BTreeMap<String, Device>,
    #[serde(default)]
    pub sms_mfa: bool,
    #[serde(default)]
    pub email_mfa: bool,
    #[serde(default)]
    pub preferred_mfa: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Device {
    name: Option<String>,
    remembered: bool,
    confirmed: bool,
    created: i64,
    updated: i64,
}

fn device_view(key: &str, d: &Device) -> Value {
    let mut attributes = vec![json!({
        "Name": "device_status",
        "Value": if d.remembered { "remembered" } else { "not_remembered" },
    })];
    if let Some(name) = &d.name {
        attributes.push(json!({"Name": "device_name", "Value": name}));
    }
    json!({
        "DeviceKey": key,
        "DeviceAttributes": attributes,
        "DeviceCreateDate": d.created,
        "DeviceLastModifiedDate": d.updated,
        "DeviceLastAuthenticatedDate": d.created,
    })
}

fn no_device() -> mcle_sdk::CloudError {
    not_found("Device does not exist.")
}

impl Cognito {
    fn extras(&self) -> Store<Extra> {
        Store::new(self.host.state.clone(), "cognito-user-extra")
    }

    pub(crate) fn extra(&self, ctx: &RequestContext, pool: &Pool, user: &User) -> Extra {
        self.extras()
            .get(&ctx.sandbox, &format!("{}/{}", pool.id, user.id))
            .unwrap_or_default()
    }

    pub(crate) fn save_extra(
        &self,
        ctx: &RequestContext,
        pool: &Pool,
        user: &User,
        extra: &Extra,
    ) -> Result<()> {
        self.extras()
            .put(&ctx.sandbox, &format!("{}/{}", pool.id, user.id), extra)
    }

    /// A pool that tracks devices names a new one in every password sign-in.
    pub(crate) fn new_device(
        &self,
        ctx: &RequestContext,
        pool: &Pool,
        user: &User,
        result: &mut Value,
    ) -> Result<()> {
        if pool.settings["DeviceConfiguration"].is_null() {
            return Ok(());
        }
        let region = pool.settings["_region"].as_str().unwrap_or_default();
        let key = format!("{region}_{}", self.host.ids.uuid());
        let now = self.dir.now();
        let mut extra = self.extra(ctx, pool, user);
        // Unconfirmed keys of earlier sign-ins are of no more use.
        extra.devices.retain(|_, d| d.confirmed);
        extra.devices.insert(
            key.clone(),
            Device {
                name: None,
                remembered: false,
                confirmed: false,
                created: now,
                updated: now,
            },
        );
        self.save_extra(ctx, pool, user, &extra)?;
        result["NewDeviceMetadata"] = json!({
            "DeviceKey": key,
            "DeviceGroupKey": format!("-{}", self.host.ids.alnum(8)),
        });
        Ok(())
    }

    /// The device operations of a user, named by an access token or by an administrator.
    pub(crate) fn device_op(
        &self,
        ctx: &RequestContext,
        body: &Value,
        admin: bool,
        op: &str,
    ) -> Result<Value> {
        let (pool, user) = if admin {
            self.admin_user(ctx, body)?
        } else {
            let (pool, user, _) = self.token_user(ctx, body)?;
            (pool, user)
        };
        let mut extra = self.extra(ctx, &pool, &user);
        let key = || required(body, "DeviceKey");
        let out = match op {
            "ListDevices" => {
                let items: Vec<Value> = extra
                    .devices
                    .iter()
                    .filter(|(_, d)| d.confirmed)
                    .map(|(k, d)| device_view(k, d))
                    .collect();
                return Ok(pools::paged(
                    "Devices",
                    items,
                    body,
                    "Limit",
                    "PaginationToken",
                ));
            }
            "GetDevice" => {
                let key = key()?;
                let d = extra
                    .devices
                    .get(key)
                    .filter(|d| d.confirmed)
                    .ok_or_else(no_device)?;
                return Ok(json!({"Device": device_view(key, d)}));
            }
            "ConfirmDevice" => {
                let ask = pool.settings["DeviceConfiguration"]["DeviceOnlyRememberedOnUserPrompt"]
                    == true;
                let now = self.dir.now();
                let d = extra.devices.get_mut(key()?).ok_or_else(no_device)?;
                d.confirmed = true;
                d.remembered = !ask;
                d.name = body["DeviceName"].as_str().map(str::to_string);
                d.updated = now;
                json!({"UserConfirmationNecessary": ask})
            }
            "ForgetDevice" => {
                extra.devices.remove(key()?).ok_or_else(no_device)?;
                json!({})
            }
            _ => {
                let status = match body["DeviceRememberedStatus"].as_str() {
                    Some("remembered") => true,
                    Some("not_remembered") | None => false,
                    Some(_) => return Err(invalid("Invalid DeviceRememberedStatus")),
                };
                let now = self.dir.now();
                let d = extra
                    .devices
                    .get_mut(key()?)
                    .filter(|d| d.confirmed)
                    .ok_or_else(no_device)?;
                d.remembered = status;
                d.updated = now;
                json!({})
            }
        };
        self.save_extra(ctx, &pool, &user, &extra)?;
        Ok(out)
    }

    pub(crate) fn add_custom_attributes(
        &self,
        ctx: &RequestContext,
        body: &Value,
    ) -> Result<Value> {
        only(body, &["UserPoolId", "CustomAttributes"])?;
        let mut pool = self.pool_of(ctx, body)?;
        let added = pools::schema(&json!({"Schema": body["CustomAttributes"]}))?;
        if added.is_empty() {
            return Err(invalid("CustomAttributes is required"));
        }
        let mut schema = pool.settings["Schema"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        for a in added {
            if !a["Name"].as_str().is_some_and(|n| n.starts_with("custom:")) {
                return Err(invalid("Only custom attributes can be added"));
            }
            if schema.iter().any(|s| s["Name"] == a["Name"]) {
                return Err(invalid(format!(
                    "{}: Existing attribute already has the name",
                    a["Name"].as_str().unwrap_or_default()
                )));
            }
            schema.push(a);
        }
        if schema.len() > 50 {
            return Err(invalid("A user pool has at most 50 custom attributes"));
        }
        pool.settings["Schema"] = Value::Array(schema);
        pool.updated = self.dir.now();
        self.dir
            .save_pool(&ctx.sandbox, &pool)
            .map_err(cognito_error)?;
        Ok(json!({}))
    }
}
