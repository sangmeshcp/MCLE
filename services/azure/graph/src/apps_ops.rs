//! Applications and their secrets.

use crate::{bad, created, exists, flag, gen, internal, not_found, only, page, param, text};
use crate::{Call, Graph, Result};
use mcle_cloud_azure::{apps, tokens};
use mcle_engine_directory::{Client, PasswordHash};
use mcle_sdk::{OpId, OpOutput};
use serde_json::{json, Map, Value};
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

const MEMBERS: &[&str] = &[
    "displayName",
    "description",
    "signInAudience",
    "identifierUris",
    "web",
    "spa",
    "publicClient",
    "appRoles",
    "isFallbackPublicClient",
    "tags",
];
const PLATFORMS: &[&str] = &["web", "spa", "publicClient"];
const SECRET_LIFETIME_SECS: i64 = 2 * 365 * 24 * 3600;
const MAX_SECRETS: usize = 20;
const MAX_LIST: usize = 256;

fn list<'a>(value: &'a Value, name: &str) -> Result<&'a [Value]> {
    match value {
        Value::Null => Ok(&[]),
        Value::Array(a) if a.len() <= MAX_LIST => Ok(a),
        _ => Err(bad(format!("Property '{name}' must be a list."))),
    }
}

/// A redirect URI is compared byte for byte, so only shape is checked here.
fn redirect_uri(value: &Value) -> Result<()> {
    let ok = value.as_str().is_some_and(|u| {
        let scheme = u.split_once("://").map(|s| s.0.to_ascii_lowercase());
        scheme.is_some_and(|s| !["javascript", "data", "file"].contains(&s.as_str()))
            && u.len() <= 256
            && !u.contains(['#', '*'])
            && !u.chars().any(|c| c.is_whitespace() || c.is_control())
    });
    ok.then_some(()).ok_or_else(|| bad("Invalid redirect URI."))
}

fn app_roles(value: &Value) -> Result<()> {
    let mut ids = Vec::new();
    for role in list(value, "appRoles")? {
        only(
            role,
            &[
                "id",
                "value",
                "displayName",
                "description",
                "allowedMemberTypes",
                "isEnabled",
            ],
        )?;
        let id = text(role, "id")?;
        text(role, "value")?;
        flag(role, "isEnabled", true)?;
        if ids.contains(&id) {
            return Err(bad("appRoles ids must be unique."));
        }
        ids.push(id);
    }
    Ok(())
}

/// The application as Graph returns it: never a secret or its hash.
fn view(app: &Client) -> Value {
    let mut out: Map<String, Value> = app.settings.as_object().cloned().unwrap_or_default();
    let secrets: Vec<Value> = out
        .remove("_secrets")
        .and_then(|s| s.as_array().cloned())
        .unwrap_or_default()
        .iter()
        .map(|s| s["public"].clone())
        .collect();
    out.insert("passwordCredentials".into(), json!(secrets));
    out.insert("appId".into(), json!(app.id));
    out.insert("displayName".into(), json!(app.name));
    Value::Object(out)
}

fn stamp(t: i64) -> String {
    OffsetDateTime::from_unix_timestamp(t)
        .ok()
        .and_then(|t| t.format(&Rfc3339).ok())
        .unwrap_or_default()
}

fn instant(value: &Value, default: i64) -> Result<i64> {
    match value {
        Value::Null => Ok(default),
        v => v
            .as_str()
            .and_then(|s| OffsetDateTime::parse(s, &Rfc3339).ok())
            .map(OffsetDateTime::unix_timestamp)
            .ok_or_else(|| bad("Invalid date.")),
    }
}

impl Graph {
    fn application(&self, call: &Call<'_>, object_id: &str) -> Result<Client> {
        apps::applications(&self.host, &call.ctx.sandbox, &call.tenant)
            .into_iter()
            .find(|a| a.settings["id"] == object_id)
            .ok_or_else(|| not_found(object_id))
    }

    fn save_application(&self, call: &Call<'_>, app: &Client) -> Result<()> {
        self.dir
            .save_client(&call.ctx.sandbox, app)
            .map_err(internal)
    }

    /// Applies and validates the writable properties.
    fn apply(&self, call: &Call<'_>, app: &mut Client, body: &Value) -> Result<()> {
        only(body, MEMBERS)?;
        if !body["displayName"].is_null() {
            app.name = text(body, "displayName")?.to_string();
        }
        if !matches!(body["signInAudience"].as_str(), None | Some("AzureADMyOrg")) {
            return Err(bad("MCLE supports only single-tenant applications."));
        }
        for platform in PLATFORMS {
            if !body[platform].is_null() {
                only(&body[platform], &["redirectUris"])?;
                for u in list(&body[platform]["redirectUris"], "redirectUris")? {
                    redirect_uri(u)?;
                }
            }
        }
        let taken = apps::applications(&self.host, &call.ctx.sandbox, &call.tenant);
        for uri in list(&body["identifierUris"], "identifierUris")? {
            let uri = uri
                .as_str()
                .filter(|u| u.starts_with("api://") && u.len() <= 256)
                .ok_or_else(|| bad("An identifier URI must start with api://."))?;
            if taken.iter().any(|a| {
                a.id != app.id
                    && a.settings["identifierUris"]
                        .as_array()
                        .is_some_and(|l| l.iter().any(|u| u == uri))
            }) {
                return Err(exists("Another object with the same value for property identifierUris already exists."));
            }
        }
        app_roles(&body["appRoles"])?;
        flag(body, "isFallbackPublicClient", false)?;
        list(&body["tags"], "tags")?;
        if let (Some(to), Some(from)) = (app.settings.as_object_mut(), body.as_object()) {
            for (k, v) in from {
                if k != "displayName" && MEMBERS.contains(&k.as_str()) {
                    to.insert(k.clone(), v.clone());
                }
            }
        }
        app.updated = self.dir.now();
        Ok(())
    }

    fn add_password(&self, call: &Call<'_>, mut app: Client) -> Result<OpOutput> {
        only(&call.input.body, &["passwordCredential"])?;
        let asked = &call.input.body["passwordCredential"];
        if !asked.is_null() {
            only(asked, &["displayName", "startDateTime", "endDateTime"])?;
        }
        let now = self.dir.now();
        let start = instant(&asked["startDateTime"], now)?;
        let end = instant(
            &asked["endDateTime"],
            start.saturating_add(SECRET_LIFETIME_SECS),
        )?;
        if end <= start {
            return Err(bad("endDateTime must be after startDateTime."));
        }
        let secret = self.host.ids.pick_alphabet(
            40,
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-._~",
        );
        let mut public = json!({
            "keyId": self.host.ids.uuid().to_string(),
            "displayName": asked["displayName"],
            "hint": secret.get(..3),
            "startDateTime": stamp(start),
            "endDateTime": stamp(end),
            "secretText": null,
        });
        let hash = PasswordHash::new(&secret).map_err(internal)?;
        let entry = json!({"public": public, "hash": hash, "start": start, "end": end});
        let secrets = app.settings["_secrets"]
            .as_array_mut()
            .ok_or_else(|| internal(()))?;
        if secrets.len() >= MAX_SECRETS {
            return Err(bad("The application has too many password credentials."));
        }
        secrets.push(entry);
        self.save_application(call, &app)?;
        public["secretText"] = json!(secret);
        Ok(OpOutput::json(public))
    }

    pub(crate) fn applications(&self, op: OpId, call: &Call<'_>) -> Option<Result<OpOutput>> {
        use gen::op::*;
        let ours = [
            APPLICATIONS_CREATE,
            APPLICATIONS_LIST,
            APPLICATIONS_GET,
            APPLICATIONS_UPDATE,
            APPLICATIONS_DELETE,
            APPLICATIONS_ADD_PASSWORD,
            APPLICATIONS_REMOVE_PASSWORD,
        ];
        ours.contains(&op).then(|| self.application_op(op, call))
    }

    fn application_op(&self, op: OpId, call: &Call<'_>) -> Result<OpOutput> {
        use gen::op::*;
        let sb = &call.ctx.sandbox;
        let body = &call.input.body;
        if op == APPLICATIONS_CREATE {
            text(body, "displayName")?;
            let now = self.dir.now();
            let mut app = Client {
                id: self.host.ids.uuid().to_string(),
                pool: apps::pool(&call.tenant),
                name: String::new(),
                secret: None,
                created: now,
                updated: now,
                settings: json!({
                    "id": self.host.ids.uuid().to_string(),
                    "createdDateTime": stamp(now),
                    "signInAudience": "AzureADMyOrg",
                    "identifierUris": [],
                    "appRoles": [],
                    "_secrets": [],
                }),
            };
            self.apply(call, &mut app, body)?;
            self.save_application(call, &app)?;
            return Ok(created(view(&app)));
        }
        if op == APPLICATIONS_LIST {
            let items = apps::applications(&self.host, sb, &call.tenant)
                .iter()
                .map(view)
                .collect();
            let base = &call.ctx.public_base_url;
            return page(call.input, base, "/v1.0/applications", items).map(OpOutput::json);
        }
        let id = param(call.input, "id")?;
        let mut app = self.application(call, id)?;
        match op {
            APPLICATIONS_GET => Ok(OpOutput::json(view(&app))),
            APPLICATIONS_UPDATE => {
                self.apply(call, &mut app, body)?;
                self.save_application(call, &app)?;
                Ok(OpOutput::empty(204))
            }
            APPLICATIONS_DELETE => {
                self.delete_principal(call, &tokens::object_id(&app.id));
                self.dir
                    .delete_client(sb, &app.pool, &app.id)
                    .map_err(internal)?;
                Ok(OpOutput::empty(204))
            }
            APPLICATIONS_ADD_PASSWORD => self.add_password(call, app),
            _ => {
                only(body, &["keyId"])?;
                let key = text(body, "keyId")?;
                let secrets = app.settings["_secrets"]
                    .as_array_mut()
                    .ok_or_else(|| internal(()))?;
                let before = secrets.len();
                secrets.retain(|s| s["public"]["keyId"] != key);
                if secrets.len() == before {
                    return Err(not_found(key));
                }
                self.save_application(call, &app)?;
                Ok(OpOutput::empty(204))
            }
        }
    }
}
