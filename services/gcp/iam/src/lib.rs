#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use base64::Engine;
use mcle_cloud_gcp::iam;
use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::io::Body;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest, Store,
};
use rsa::pkcs8::{EncodePrivateKey, LineEnding};
use rsa::{Generate, PrivateKey};
use serde_json::{json, Value};
use std::sync::Arc;
use time::format_description::well_known::Rfc3339;

const ACCOUNTS: &str = "gcp-service-accounts";
const KEYS: &str = "gcp-service-account-keys";

pub struct Iam {
    generic: GenericCrudFacade,
    host: Host,
    accounts: Store<Value>,
    keys: Store<Value>,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    Arc::new(Iam {
        generic: GenericCrudFacade::new(
            host,
            &gen::MANIFEST,
            &gen::ROUTES,
            &gen::OPS,
            &gen::CRUD_RESOURCES,
            shaper,
        ),
        host: host.clone(),
        accounts: Store::new(host.state.clone(), ACCOUNTS),
        keys: Store::new(host.state.clone(), KEYS),
    })
}

fn error(kind: ErrorKind, status: &str, msg: impl Into<String>) -> CloudError {
    CloudError::new(kind, msg).with_code(status)
}

fn digits(host: &Host, n: usize) -> String {
    let s = host.ids.pick_alphabet(n, b"0123456789");
    format!("1{}", &s[1..])
}

impl Iam {
    async fn crud_op(
        &self,
        ctx: &RequestContext,
        name: &str,
        input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let op = gen::OPS
            .iter()
            .find(|o| o.name == name)
            .ok_or_else(|| CloudError::internal("crud op"))?;
        self.generic.serve(ctx, op, input).await
    }

    /// Role id syntax, stale-etag detection, parent checks and list paging on top of the generic store.
    /// IAM evaluation reads custom roles from the cloud's own record of them.
    fn record_role(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
        body: &Body,
    ) -> Result<(), CloudError> {
        let Some((parent, verb)) = op.split_once(".roles.") else {
            return Ok(());
        };
        match (verb, body) {
            ("create" | "patch", Body::Json(role)) => {
                iam::put_role(&self.host, &ctx.sandbox, role)?
            }
            ("delete", _) => {
                let owner = input.param(&format!("{parent}Id")).unwrap_or_default();
                let id = input.param("rolesId").unwrap_or_default();
                let name = format!("{parent}/{owner}/roles/{id}");
                iam::remove_role(&self.host, &ctx.sandbox, &name);
            }
            _ => {}
        }
        Ok(())
    }

    async fn serve_crud(
        &self,
        ctx: &RequestContext,
        meta: &OpMeta,
        input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        const POOL_GET: &str = "projects.locations.workloadIdentityPools.get";
        match meta.name {
            "projects.roles.create" | "organizations.roles.create" => {
                let id = input.body_str("roleId").unwrap_or_default();
                let valid = (3..=64).contains(&id.len())
                    && id
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.');
                if !valid {
                    return Err(error(ErrorKind::InvalidArgument, "INVALID_ARGUMENT", format!("Role id {id:?} must be 3-64 characters of letters, digits, '_' or '.'.")));
                }
            }
            "projects.roles.patch" | "organizations.roles.patch" => {
                if let Some(sent) = input.body_str("etag") {
                    let get = meta.name.replace(".patch", ".get");
                    let current = self.crud_op(ctx, &get, input.clone()).await?;
                    if let Body::Json(role) = &current.body {
                        if role["etag"].as_str() != Some(sent) {
                            return Err(error(ErrorKind::Conflict, "ABORTED", "There were concurrent policy changes. Please retry the whole read-modify-write with exponential backoff."));
                        }
                    }
                }
            }
            "projects.locations.workloadIdentityPools.providers.create"
            | "projects.locations.workloadIdentityPools.providers.list" => {
                self.crud_op(ctx, POOL_GET, input.clone()).await?;
            }
            _ => {}
        }
        let mut out = self.generic.serve(ctx, meta, input.clone()).await?;
        self.record_role(ctx, meta.name, &input, &out.body)?;
        let field = match meta.name {
            "projects.roles.list" | "organizations.roles.list" => "roles",
            "projects.locations.workloadIdentityPools.list" => "workloadIdentityPools",
            "projects.locations.workloadIdentityPools.providers.list" => {
                "workloadIdentityPoolProviders"
            }
            _ => return Ok(out),
        };
        if let Body::Json(body) = &mut out.body {
            let size = input
                .query("pageSize")
                .and_then(|n| n.parse::<usize>().ok())
                .filter(|n| *n > 0)
                .unwrap_or(300);
            let start = input
                .query("pageToken")
                .and_then(|t| t.parse::<usize>().ok())
                .unwrap_or(0);
            if let Some(items) = body.get_mut(field).and_then(Value::as_array_mut) {
                let end = start.saturating_add(size).min(items.len());
                let more = end < items.len();
                *items = items.get(start.min(end)..end).unwrap_or_default().to_vec();
                if more {
                    body["nextPageToken"] = json!(end.to_string());
                }
            }
        }
        Ok(out)
    }

    /// The account addressed by `projects/{p}/serviceAccounts/{email or uniqueId}` (`p` may be `-`).
    fn find(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        let project = input.param("projectsId").unwrap_or("-");
        let id = input.param("serviceAccountsId").unwrap_or_default();
        self.accounts
            .list(&ctx.sandbox, "")
            .into_iter()
            .map(|(_, a)| a)
            .find(|a| {
                (project == "-" || a["projectId"] == project)
                    && (a["email"] == id || a["uniqueId"] == id)
            })
            .ok_or_else(|| {
                error(
                    ErrorKind::NotFound,
                    "NOT_FOUND",
                    format!("Service account projects/{project}/serviceAccounts/{id} not found."),
                )
            })
    }

    fn key_meta(key: &Value) -> Value {
        let mut k = key.clone();
        if let Some(o) = k.as_object_mut() {
            o.remove("privateKeyData");
        }
        k
    }

    fn create_key(
        &self,
        ctx: &RequestContext,
        account: &Value,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let email = account["email"].as_str().unwrap_or_default();
        let key_id = self.host.ids.hex(40);
        let pem = PrivateKey::generate()
            .to_pkcs8_pem(LineEnding::LF)
            .map_err(|e| CloudError::internal(e.to_string()))?;
        let file = json!({
            "type": "service_account",
            "project_id": account["projectId"],
            "private_key_id": key_id,
            "private_key": pem.as_str(),
            "client_email": email,
            "client_id": account["uniqueId"],
            "auth_uri": "https://accounts.google.com/o/oauth2/auth",
            "token_uri": format!("{}/token", ctx.public_base_url),
            "auth_provider_x509_cert_url": "https://www.googleapis.com/oauth2/v1/certs",
            "client_x509_cert_url": format!("https://www.googleapis.com/robot/v1/metadata/x509/{email}"),
            "universe_domain": "googleapis.com",
        });
        let now = self.host.clock.now().format(&Rfc3339).unwrap_or_default();
        let key = json!({
            "name": format!("{}/keys/{key_id}", account["name"].as_str().unwrap_or_default()),
            "privateKeyType": input.body.get("privateKeyType").cloned().unwrap_or(json!("TYPE_GOOGLE_CREDENTIALS_FILE")),
            "keyAlgorithm": input.body.get("keyAlgorithm").cloned().unwrap_or(json!("KEY_ALG_RSA_2048")),
            "privateKeyData": base64::engine::general_purpose::STANDARD.encode(file.to_string()),
            "validAfterTime": now,
            "validBeforeTime": "9999-12-31T23:59:59Z",
            "keyOrigin": "GOOGLE_PROVIDED",
            "keyType": "USER_MANAGED",
            "disabled": false,
        });
        self.keys.put(
            &ctx.sandbox,
            &format!("{email}/{key_id}"),
            &Self::key_meta(&key),
        )?;
        Ok(key)
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Iam {
    fn manifest(&self) -> &'static ServiceManifest {
        &gen::MANIFEST
    }
    fn routes(&self) -> &'static RouteTable {
        &gen::ROUTES
    }
    fn ops(&self) -> &'static [OpMeta] {
        &gen::OPS
    }

    async fn dispatch(
        &self,
        ctx: &RequestContext,
        op: OpId,
        input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        if meta.crud.is_some() {
            return self.serve_crud(ctx, meta, input).await;
        }
        if meta.name == "projects.locations.workloadIdentityPools.listAttestationRules" {
            let get = gen::OPS
                .iter()
                .find(|o| o.name == "projects.locations.workloadIdentityPools.get")
                .ok_or_else(|| CloudError::internal("pool get"))?;
            self.generic.serve(ctx, get, input).await?;
            return Ok(OpOutput::json(json!({})));
        }
        let sb = &ctx.sandbox;
        let op = meta.name.trim_start_matches("projects.serviceAccounts.");
        if op.ends_with("IamPolicy") || op == "testIamPermissions" {
            let account = self.find(ctx, &input)?;
            let name = account["name"].as_str().unwrap_or_default().to_string();
            if let Some(out) = iam::serve_policy_op(&self.host, ctx, meta.name, &name, &input) {
                return out;
            }
        }
        Ok(OpOutput::json(match op {
            "actAs" => {
                self.find(ctx, &input)?;
                json!({})
            }
            "create" => {
                let project = input.param("projectsId").unwrap_or_default();
                let account_id = input.body_str("accountId").unwrap_or_default();
                let valid = (6..=30).contains(&account_id.len())
                    && account_id.starts_with(|c: char| c.is_ascii_lowercase())
                    && account_id
                        .chars()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
                if !valid {
                    return Err(error(ErrorKind::InvalidArgument, "INVALID_ARGUMENT", format!("Account ID {account_id:?} must be 6-30 lowercase letters, digits or hyphens, starting with a letter.")));
                }
                let email = format!("{account_id}@{project}.iam.gserviceaccount.com");
                let sa = input
                    .body
                    .get("serviceAccount")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                let unique = digits(&self.host, 21);
                let account = json!({
                    "name": format!("projects/{project}/serviceAccounts/{email}"),
                    "projectId": project,
                    "uniqueId": unique,
                    "email": email,
                    "displayName": sa.get("displayName").cloned().unwrap_or(json!("")),
                    "description": sa.get("description").cloned().unwrap_or(Value::Null),
                    "etag": "MDEwMjE5MjA=",
                    "oauth2ClientId": unique,
                    "disabled": false,
                });
                if !self
                    .accounts
                    .insert_new(sb, &format!("{project}/{email}"), &account)?
                {
                    return Err(error(ErrorKind::AlreadyExists, "ALREADY_EXISTS", format!("Service account {account_id} already exists within project projects/{project}.")));
                }
                account
            }
            "get" => self.find(ctx, &input)?,
            "list" => {
                let project = input.param("projectsId").unwrap_or_default();
                let accounts: Vec<Value> = self
                    .accounts
                    .list(sb, &format!("{project}/"))
                    .into_iter()
                    .map(|(_, a)| a)
                    .collect();
                if accounts.is_empty() {
                    json!({})
                } else {
                    json!({ "accounts": accounts })
                }
            }
            "patch" => {
                let mut account = self.find(ctx, &input)?;
                let sa = input
                    .body
                    .get("serviceAccount")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                let mask = input
                    .body_str("updateMask")
                    .unwrap_or("displayName,description");
                for f in mask.split(',').map(str::trim) {
                    if let (Some(v), "displayName" | "description") = (sa.get(f), f) {
                        account[f] = v.clone();
                    }
                }
                let key = format!(
                    "{}/{}",
                    account["projectId"].as_str().unwrap_or_default(),
                    account["email"].as_str().unwrap_or_default()
                );
                self.accounts.put(sb, &key, &account)?;
                account
            }
            "delete" => {
                let account = self.find(ctx, &input)?;
                let email = account["email"].as_str().unwrap_or_default();
                self.accounts.delete(
                    sb,
                    &format!(
                        "{}/{email}",
                        account["projectId"].as_str().unwrap_or_default()
                    ),
                );
                for (k, _) in self.keys.list(sb, &format!("{email}/")) {
                    self.keys.delete(sb, &k);
                }
                json!({})
            }
            "keys.create" => {
                let account = self.find(ctx, &input)?;
                self.create_key(ctx, &account, &input)?
            }
            "keys.list" => {
                let account = self.find(ctx, &input)?;
                let keys: Vec<Value> = self
                    .keys
                    .list(
                        sb,
                        &format!("{}/", account["email"].as_str().unwrap_or_default()),
                    )
                    .into_iter()
                    .map(|(_, k)| k)
                    .collect();
                json!({ "keys": keys })
            }
            "keys.get" | "keys.delete" => {
                let account = self.find(ctx, &input)?;
                let k = format!(
                    "{}/{}",
                    account["email"].as_str().unwrap_or_default(),
                    input.param("keysId").unwrap_or_default()
                );
                let key = self.keys.get(sb, &k).ok_or_else(|| {
                    error(
                        ErrorKind::NotFound,
                        "NOT_FOUND",
                        format!("Key {k} not found."),
                    )
                })?;
                if op == "keys.delete" {
                    self.keys.delete(sb, &k);
                    json!({})
                } else {
                    key
                }
            }
            _ => return Err(CloudError::not_implemented(&ctx.service, &ctx.op)),
        }))
    }
}
