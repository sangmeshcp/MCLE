//! Cognito identity pools: identities, and temporary credentials for the role the pool assigns
//! to guests or to users signed in to one of its user pools.

#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

mod developer;
mod roles;

use mcle_cloud_aws::{authz::evaluate_documents, sessions};
use mcle_engine_crud::CrudEngine;
use mcle_engine_directory::{signer_name, Directory};
use mcle_sdk::{
    CloudAdapter, CloudError, Decision, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext,
    RouteTable, Scope, ServiceFacade, ServiceManifest, Store,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

const POOLS: &str = "cognito-identity-pools";
const IDENTITIES: &str = "cognito-identities";
const CREDENTIAL_SECS: i64 = 3600;
const FEDERATED: &str = "cognito-identity.amazonaws.com";
const POOL_MEMBERS: &[&str] = &[
    "IdentityPoolId",
    "IdentityPoolName",
    "AllowUnauthenticatedIdentities",
    "AllowClassicFlow",
    "CognitoIdentityProviders",
    "IdentityPoolTags",
    "DeveloperProviderName",
    "OpenIdConnectProviderARNs",
    "SamlProviderARNs",
    "SupportedLoginProviders",
];

pub struct Identities {
    host: Host,
    dir: Directory,
    roles: CrudEngine,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Identities {
        host: host.clone(),
        dir: Directory::new(host),
        roles: CrudEngine::new(host),
    })
}

type Result<T> = std::result::Result<T, CloudError>;

#[derive(Clone, Serialize, Deserialize)]
struct Pool {
    account: String,
    region: String,
    body: Value,
    roles: Value,
    #[serde(default)]
    role_mappings: Value,
    #[serde(default)]
    principal_tags: Value,
}

#[derive(Clone, Serialize, Deserialize)]
struct Identity {
    pool: String,
    /// Login provider to the subject it vouched for.
    logins: BTreeMap<String, String>,
    created: i64,
    #[serde(default)]
    modified: i64,
    /// Developer user ids linked to the identity.
    #[serde(default)]
    developer: BTreeSet<String>,
}

/// A login a token proved.
struct Login {
    subject: String,
    claims: Value,
}

fn fail(code: &str, message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code(code)
}

fn invalid(message: impl Into<String>) -> CloudError {
    fail("InvalidParameterException", message)
}

fn not_authorized(message: &str) -> CloudError {
    fail("NotAuthorizedException", message)
}

fn missing(id: &str) -> CloudError {
    fail(
        "ResourceNotFoundException",
        format!("IdentityPool '{id}' not found."),
    )
}

fn required<'a>(body: &'a Value, key: &str) -> Result<&'a str> {
    body[key]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| invalid(format!("Missing required parameter {key}")))
}

fn scope(ctx: &RequestContext) -> (String, String) {
    match &ctx.scope {
        Scope::Aws { account, region } => (account.clone(), region.clone()),
        _ => ("000000000000".into(), "us-east-1".into()),
    }
}

fn view(id: &str, pool: &Pool) -> Value {
    let mut out = pool.body.clone();
    out["IdentityPoolId"] = json!(id);
    out
}

fn check(body: &Value) -> Result<()> {
    if let Some(k) = body
        .as_object()
        .into_iter()
        .flatten()
        .map(|(k, _)| k)
        .find(|k| !POOL_MEMBERS.contains(&k.as_str()))
    {
        return Err(invalid(format!("MCLE does not support {k} here")));
    }
    required(body, "IdentityPoolName")?;
    if !body["AllowUnauthenticatedIdentities"].is_boolean() {
        return Err(invalid("AllowUnauthenticatedIdentities is required"));
    }
    for p in body["CognitoIdentityProviders"]
        .as_array()
        .into_iter()
        .flatten()
    {
        required(p, "ClientId")?;
        required(p, "ProviderName")?;
    }
    Ok(())
}

impl Identities {
    fn pools(&self) -> Store<Pool> {
        Store::new(self.host.state.clone(), POOLS)
    }

    fn identities(&self) -> Store<Identity> {
        Store::new(self.host.state.clone(), IDENTITIES)
    }

    /// A signed caller sees only the pools of its own account and region.
    fn pool(&self, ctx: &RequestContext, id: &str) -> Result<Pool> {
        let pool = self
            .pools()
            .get(&ctx.sandbox, id)
            .ok_or_else(|| missing(id))?;
        if ctx.principal.access_key.is_some()
            && (pool.account.clone(), pool.region.clone()) != scope(ctx)
        {
            return Err(missing(id));
        }
        Ok(pool)
    }

    fn save(&self, ctx: &RequestContext, id: &str, pool: &Pool) -> Result<()> {
        self.pools().put(&ctx.sandbox, id, pool)
    }

    /// What each entry of `Logins` proves: an ID token of a user pool the identity pool
    /// trusts, or a token this pool issued to a developer identity.
    fn logins(
        &self,
        ctx: &RequestContext,
        pool_id: &str,
        pool: &Pool,
        logins: &Value,
    ) -> Result<BTreeMap<String, Login>> {
        let refused = || not_authorized("Invalid login token.");
        let mut out = BTreeMap::new();
        for (provider, token) in logins.as_object().unwrap_or(&Map::new()) {
            if provider == FEDERATED {
                let claims = self.own_token(ctx, pool_id, token.as_str().unwrap_or_default())?;
                let subject = claims["sub"].as_str().ok_or_else(refused)?.to_string();
                out.insert(provider.clone(), Login { subject, claims });
                continue;
            }
            let user_pool = provider
                .strip_prefix("cognito-idp.")
                .and_then(|p| p.split_once(".amazonaws.com/"))
                .map(|(_, id)| id)
                .ok_or_else(|| {
                    invalid("MCLE accepts only Cognito user pool and developer logins")
                })?;
            self.dir
                .pool(&ctx.sandbox, user_pool)
                .map_err(|_| refused())?;
            let claims = token
                .as_str()
                .and_then(|t| {
                    mcle_identity::shared_signer(&signer_name(&ctx.sandbox, user_pool))?.verify(t)
                })
                .ok_or_else(refused)?;
            let audience_allowed = pool.body["CognitoIdentityProviders"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|p| p["ProviderName"] == provider.as_str() && p["ClientId"] == claims["aud"]);
            if claims["token_use"] != "id" || !audience_allowed {
                return Err(refused());
            }
            if claims["exp"].as_i64().is_none_or(|e| e <= self.dir.now()) {
                return Err(not_authorized("Invalid login token. Token expired."));
            }
            let subject = claims["sub"].as_str().ok_or_else(refused)?.to_string();
            out.insert(provider.clone(), Login { subject, claims });
        }
        Ok(out)
    }

    /// Checks that the caller's logins are the identity's, linking them to a guest.
    fn prove(
        &self,
        ctx: &RequestContext,
        id: &str,
        identity: &mut Identity,
        pool: &Pool,
        given: &Value,
    ) -> Result<BTreeMap<String, Login>> {
        let mut logins = self.logins(ctx, &identity.pool, pool, given)?;
        let forbidden = || not_authorized(&format!("Access to Identity '{id}' is forbidden."));
        // A developer's token names the identity it was issued for.
        if let Some(own) = logins.remove(FEDERATED) {
            if own.subject != id || !logins.is_empty() {
                return Err(forbidden());
            }
            return Ok(logins);
        }
        if !identity.authenticated() {
            if !logins.is_empty() {
                identity.logins = logins
                    .iter()
                    .map(|(p, l)| (p.clone(), l.subject.clone()))
                    .collect();
                identity.modified = self.dir.now();
                self.identities().put(&ctx.sandbox, id, identity)?;
            } else if pool.body["AllowUnauthenticatedIdentities"] != true {
                return Err(forbidden());
            }
        } else if logins.is_empty()
            || logins
                .iter()
                .any(|(p, l)| identity.logins.get(p) != Some(&l.subject))
        {
            return Err(forbidden());
        }
        Ok(logins)
    }

    fn new_identity(
        &self,
        ctx: &RequestContext,
        pool_id: &str,
        pool: &Pool,
        logins: BTreeMap<String, String>,
    ) -> Result<String> {
        let id = format!("{}:{}", pool.region, self.host.ids.uuid());
        let identity = Identity {
            pool: pool_id.to_string(),
            logins,
            created: self.dir.now(),
            modified: self.dir.now(),
            developer: BTreeSet::new(),
        };
        self.identities().put(&ctx.sandbox, &id, &identity)?;
        self.dir.register(&ctx.sandbox, &id);
        Ok(id)
    }

    fn get_id(&self, ctx: &RequestContext, body: &Value) -> Result<Value> {
        let pool_id = required(body, "IdentityPoolId")?;
        let pool = self.pool(ctx, pool_id)?;
        let logins: BTreeMap<String, String> = self
            .logins(ctx, pool_id, &pool, &body["Logins"])?
            .into_iter()
            .map(|(p, l)| (p, l.subject))
            .collect();
        if logins.contains_key(FEDERATED) {
            return Err(not_authorized("Invalid login token."));
        }
        if logins.is_empty() && pool.body["AllowUnauthenticatedIdentities"] != true {
            return Err(not_authorized(
                "Unauthenticated access is not supported for this identity pool.",
            ));
        }
        let known = self
            .identities()
            .list(&ctx.sandbox, "")
            .into_iter()
            .find(|(_, i)| {
                i.pool == pool_id && logins.iter().any(|(p, s)| i.logins.get(p) == Some(s))
            });
        let id = match known {
            Some((id, _)) => id,
            None => self.new_identity(ctx, pool_id, &pool, logins)?,
        };
        Ok(json!({ "IdentityId": id }))
    }

    /// The role's trust policy must let identities of this pool, of this kind, assume it.
    fn trusted(
        &self,
        ctx: &RequestContext,
        pool: &Pool,
        pool_id: &str,
        role: &str,
        amr: &str,
    ) -> bool {
        let name = role.rsplit('/').next().unwrap_or_default();
        let record = self
            .roles
            .get(&ctx.sandbox, "role", &format!("{}/{name}", pool.account));
        let Some(record) = record.filter(|r| r.body["Arn"] == role) else {
            return false;
        };
        let document: Value = record.body["AssumeRolePolicyDocument"]
            .as_str()
            .and_then(|d| serde_json::from_str(d).ok())
            .unwrap_or_default();
        let statements = match &document["Statement"] {
            Value::Array(a) => a.clone(),
            s => vec![s.clone()],
        };
        let federated: Vec<Value> = statements
            .into_iter()
            .filter(|s| match &s["Principal"]["Federated"] {
                Value::Array(a) => a.iter().any(|p| p == FEDERATED),
                p => p == FEDERATED,
            })
            .map(|mut s| {
                // A trust policy names no resource: the role itself is implied.
                s["Resource"] = json!("*");
                s
            })
            .collect();
        let context = BTreeMap::from([
            (format!("{FEDERATED}:aud"), pool_id.to_string()),
            (format!("{FEDERATED}:amr"), amr.to_string()),
        ]);
        matches!(
            evaluate_documents(
                &[("trust".into(), json!({ "Statement": federated }))],
                "sts:AssumeRoleWithWebIdentity",
                None,
                &context,
            ),
            Decision::Allow { .. }
        )
    }

    fn credentials(&self, ctx: &RequestContext, body: &Value) -> Result<Value> {
        let id = required(body, "IdentityId")?;
        let unknown = || {
            fail(
                "ResourceNotFoundException",
                format!("Identity '{id}' not found."),
            )
        };
        let mut identity = self
            .identities()
            .get(&ctx.sandbox, id)
            .ok_or_else(unknown)?;
        let pool = self
            .pools()
            .get(&ctx.sandbox, &identity.pool)
            .ok_or_else(unknown)?;
        let logins = self.prove(ctx, id, &mut identity, &pool, &body["Logins"])?;
        let kind = if identity.authenticated() {
            "authenticated"
        } else {
            "unauthenticated"
        };
        let custom = body["CustomRoleArn"].as_str();
        let chosen = if identity.authenticated() {
            let all: Vec<_> = logins.iter().collect();
            roles::authenticated_role(&pool, &all, custom)?
        } else if custom.is_some() {
            return Err(invalid("CustomRoleArn needs a role mapping"));
        } else {
            pool.roles[kind].clone()
        };
        let role = chosen
            .as_str()
            .filter(|r| self.trusted(ctx, &pool, &identity.pool, r, kind))
            .ok_or_else(|| {
                fail(
                    "InvalidIdentityPoolConfigurationException",
                    "Invalid identity pool configuration. Check assigned IAM roles for this pool.",
                )
            })?;
        let name = role.rsplit('/').next().unwrap_or_default();
        let mut session = sessions::mint(
            &self.host,
            &pool.account,
            &format!(
                "arn:aws:sts::{}:assumed-role/{name}/CognitoIdentityCredentials",
                pool.account
            ),
            &format!("AROA{}:CognitoIdentityCredentials", self.host.ids.hex(16)),
            CREDENTIAL_SECS,
        );
        session.sandbox = Some(ctx.sandbox.0.clone());
        session.role_arn = Some(role.to_string());
        sessions::save(&self.host, &session);
        Ok(json!({"IdentityId": id, "Credentials": {
            "AccessKeyId": session.access_key_id,
            "SecretKey": session.secret_access_key,
            "SessionToken": session.session_token,
            "Expiration": self.dir.now() + CREDENTIAL_SECS,
        }}))
    }
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for Identities {
    fn manifest(&self) -> &'static ServiceManifest {
        &gen::MANIFEST
    }
    fn routes(&self) -> &'static RouteTable {
        &gen::ROUTES
    }
    fn ops(&self) -> &'static [OpMeta] {
        &gen::OPS
    }

    async fn dispatch(&self, ctx: &RequestContext, op: OpId, input: OpInput) -> Result<OpOutput> {
        let _turn = TURN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        use gen::op::*;
        let b = &input.body;
        let out = match op {
            CREATE_IDENTITY_POOL => {
                check(b)?;
                let (account, region) = scope(ctx);
                let id = format!("{region}:{}", self.host.ids.uuid());
                let mut body = b.clone();
                if let Some(o) = body.as_object_mut() {
                    o.remove("IdentityPoolId");
                }
                let pool = Pool {
                    account,
                    region,
                    body,
                    roles: json!({}),
                    role_mappings: Value::Null,
                    principal_tags: Value::Null,
                };
                self.save(ctx, &id, &pool)?;
                self.dir.register(&ctx.sandbox, &id);
                view(&id, &pool)
            }
            DESCRIBE_IDENTITY_POOL => {
                let id = required(b, "IdentityPoolId")?;
                view(id, &self.pool(ctx, id)?)
            }
            UPDATE_IDENTITY_POOL => {
                check(b)?;
                let id = required(b, "IdentityPoolId")?;
                let mut pool = self.pool(ctx, id)?;
                pool.body = b.clone();
                if let Some(o) = pool.body.as_object_mut() {
                    o.remove("IdentityPoolId");
                }
                self.save(ctx, id, &pool)?;
                view(id, &pool)
            }
            DELETE_IDENTITY_POOL => {
                let id = required(b, "IdentityPoolId")?;
                self.pool(ctx, id)?;
                self.pools().delete(&ctx.sandbox, id);
                for (key, identity) in self.identities().list(&ctx.sandbox, "") {
                    if identity.pool == id {
                        self.identities().delete(&ctx.sandbox, &key);
                    }
                }
                json!({})
            }
            LIST_IDENTITY_POOLS => {
                let mine = scope(ctx);
                let limit = b["MaxResults"].as_u64().unwrap_or(60).clamp(1, 60);
                let from = b["NextToken"]
                    .as_str()
                    .and_then(|t| t.parse::<usize>().ok())
                    .unwrap_or(0);
                let all: Vec<Value> = self
                    .pools()
                    .list(&ctx.sandbox, "")
                    .into_iter()
                    .filter(|(_, p)| (p.account.clone(), p.region.clone()) == mine)
                    .map(|(id, p)| {
                        json!({"IdentityPoolId": id,
                            "IdentityPoolName": p.body["IdentityPoolName"]})
                    })
                    .collect();
                let page: Vec<&Value> = all
                    .iter()
                    .skip(from)
                    .take(usize::try_from(limit).unwrap_or(60))
                    .collect();
                let mut out = json!({ "IdentityPools": page });
                let next = from.saturating_add(page.len());
                if next < all.len() {
                    out["NextToken"] = json!(next.to_string());
                }
                out
            }
            SET_IDENTITY_POOL_ROLES => {
                roles::check(&b["RoleMappings"])?;
                let id = required(b, "IdentityPoolId")?;
                let mut pool = self.pool(ctx, id)?;
                let roles = b["Roles"]
                    .as_object()
                    .ok_or_else(|| invalid("Roles is required"))?;
                if roles.iter().any(|(k, v)| {
                    !["authenticated", "unauthenticated"].contains(&k.as_str()) || !v.is_string()
                }) {
                    return Err(invalid("Invalid Roles"));
                }
                pool.roles = json!(roles);
                pool.role_mappings = b["RoleMappings"].clone();
                self.save(ctx, id, &pool)?;
                json!({})
            }
            GET_IDENTITY_POOL_ROLES => {
                let id = required(b, "IdentityPoolId")?;
                let pool = self.pool(ctx, id)?;
                let mut out = json!({"IdentityPoolId": id, "Roles": pool.roles});
                if !pool.role_mappings.is_null() {
                    out["RoleMappings"] = pool.role_mappings;
                }
                out
            }
            GET_ID => self.get_id(ctx, b)?,
            GET_CREDENTIALS_FOR_IDENTITY => self.credentials(ctx, b)?,
            GET_OPEN_ID_TOKEN => self.open_id_token(ctx, b)?,
            GET_OPEN_ID_TOKEN_FOR_DEVELOPER_IDENTITY => self.developer_token(ctx, b)?,
            LOOKUP_DEVELOPER_IDENTITY => self.lookup_developer(ctx, b)?,
            MERGE_DEVELOPER_IDENTITIES => self.merge_developer(ctx, b)?,
            UNLINK_DEVELOPER_IDENTITY => self.unlink_developer(ctx, b)?,
            UNLINK_IDENTITY => self.unlink(ctx, b)?,
            DESCRIBE_IDENTITY => self.describe_identity(ctx, b)?,
            LIST_IDENTITIES => self.list_identities(ctx, b)?,
            DELETE_IDENTITIES => self.delete_identities(ctx, b)?,
            TAG_RESOURCE => self.tags(ctx, b, "TagResource")?,
            UNTAG_RESOURCE => self.tags(ctx, b, "UntagResource")?,
            LIST_TAGS_FOR_RESOURCE => self.tags(ctx, b, "ListTagsForResource")?,
            GET_PRINCIPAL_TAG_ATTRIBUTE_MAP => self.principal_tags(ctx, b, false)?,
            SET_PRINCIPAL_TAG_ATTRIBUTE_MAP => self.principal_tags(ctx, b, true)?,
            _ => return Err(CloudError::not_implemented(&ctx.service, &ctx.op)),
        };
        Ok(OpOutput::json(out))
    }
}
