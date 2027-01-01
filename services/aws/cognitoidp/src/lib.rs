#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

mod auth;
mod extras;
mod federation;
mod oauth;
mod pools;
mod srp;
mod triggers;
mod users;

use mcle_engine_directory::{Client, Directory, DirectoryError, Pool, User};
use mcle_engine_mail::MailEngine;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, ResourceId,
    RouteTable, Scope, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Map, Value};
use std::sync::Arc;

pub struct Cognito {
    host: Host,
    dir: Directory,
    mail: MailEngine,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Cognito {
        host: host.clone(),
        dir: Directory::new(host),
        mail: MailEngine::new(host),
    })
}

type Result<T> = std::result::Result<T, CloudError>;

fn fail(code: &str, message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code(code)
}

fn invalid(message: impl Into<String>) -> CloudError {
    fail("InvalidParameterException", message)
}

fn not_authorized(message: impl Into<String>) -> CloudError {
    fail("NotAuthorizedException", message)
}

fn not_found(message: impl Into<String>) -> CloudError {
    fail("ResourceNotFoundException", message)
}

fn no_such_user() -> CloudError {
    fail("UserNotFoundException", "User does not exist.")
}

fn bad_credentials() -> CloudError {
    not_authorized("Incorrect username or password.")
}

fn cognito_error(e: DirectoryError) -> CloudError {
    use DirectoryError as E;
    match e {
        E::PoolNotFound => not_found("User pool does not exist."),
        E::UserNotFound => no_such_user(),
        E::UserExists => fail("UsernameExistsException", "User account already exists"),
        E::GroupNotFound => not_found("Group not found."),
        E::GroupExists => fail(
            "GroupExistsException",
            "A group with this name already exists.",
        ),
        E::ClientNotFound => not_found("User pool client does not exist."),
        E::BadCredential => bad_credentials(),
        E::NotConfirmed => fail("UserNotConfirmedException", "User is not confirmed."),
        E::Disabled => not_authorized("User is disabled."),
        E::PolicyViolation(m) => fail(
            "InvalidPasswordException",
            format!("Password did not conform with policy: {m}"),
        ),
        E::CodeExpired => fail(
            "ExpiredCodeException",
            "Invalid code provided, please request a code again.",
        ),
        E::CodeMismatch => fail(
            "CodeMismatchException",
            "Invalid verification code provided, please try again.",
        ),
        E::Internal(m) => CloudError::internal(m),
    }
}

fn required<'a>(body: &'a Value, key: &str) -> Result<&'a str> {
    body[key]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| invalid(format!("Missing required parameter {key}")))
}

/// Refuses a member that would otherwise be ignored.
fn only(body: &Value, allowed: &[&str]) -> Result<()> {
    let empty = Map::new();
    match body
        .as_object()
        .unwrap_or(&empty)
        .keys()
        .find(|k| !allowed.contains(&k.as_str()))
    {
        Some(k) => Err(invalid(format!("MCLE does not support {k} here"))),
        None => Ok(()),
    }
}

fn aws_scope(ctx: &RequestContext) -> (String, String) {
    match &ctx.scope {
        Scope::Aws { account, region } => (account.clone(), region.clone()),
        _ => ("000000000000".into(), "us-east-1".into()),
    }
}

fn arn(ctx: &RequestContext, resource: &str) -> ResourceId {
    let (account, region) = aws_scope(ctx);
    ResourceId::Arn {
        partition: "aws".into(),
        service: "cognito-idp".into(),
        region,
        account,
        resource: resource.into(),
    }
}

/// The half of a pool id after the region, which SRP hashes.
fn pool_name(pool_id: &str) -> &str {
    pool_id.split_once('_').map_or(pool_id, |(_, n)| n)
}

impl Cognito {
    /// A signed caller sees only pools of its own account and region; a public call names a
    /// pool or client id, which already says which.
    fn pool(&self, ctx: &RequestContext, id: &str) -> Result<Pool> {
        let missing = || not_found(format!("User pool {id} does not exist."));
        let pool = self.dir.pool(&ctx.sandbox, id).map_err(|_| missing())?;
        if ctx.principal.access_key.is_some() {
            let (account, region) = aws_scope(ctx);
            if pool.settings["_account"] != account.as_str()
                || pool.settings["_region"] != region.as_str()
            {
                return Err(missing());
            }
        }
        Ok(pool)
    }

    fn pool_of(&self, ctx: &RequestContext, body: &Value) -> Result<Pool> {
        self.pool(ctx, required(body, "UserPoolId")?)
    }

    /// The client named by `ClientId`, with its pool.
    fn client(&self, ctx: &RequestContext, id: &str) -> Result<(Pool, Client)> {
        let missing = || not_found(format!("User pool client {id} does not exist."));
        let client = self.dir.client(&ctx.sandbox, id).map_err(|_| missing())?;
        let pool = self
            .dir
            .pool(&ctx.sandbox, &client.pool)
            .map_err(|_| missing())?;
        Ok((pool, client))
    }

    /// An admin call naming both: the client must be of that pool.
    fn pool_client(&self, ctx: &RequestContext, body: &Value) -> Result<(Pool, Client)> {
        let pool = self.pool_of(ctx, body)?;
        let id = required(body, "ClientId")?;
        match self.dir.client(&ctx.sandbox, id) {
            Ok(c) if c.pool == pool.id => Ok((pool, c)),
            _ => Err(not_found(format!("User pool client {id} does not exist."))),
        }
    }

    fn admin_user(&self, ctx: &RequestContext, body: &Value) -> Result<(Pool, User)> {
        let pool = self.pool_of(ctx, body)?;
        let user = self
            .find_user(ctx, &pool, required(body, "Username")?)
            .ok_or_else(no_such_user)?;
        Ok((pool, user))
    }
}

impl Cognito {
    /// The operations that only read and write the directory, one at a time. The others invoke
    /// triggers, and a lock is never held across a call to another service.
    fn stored(&self, ctx: &RequestContext, op: OpId, b: &Value) -> Result<Value> {
        use gen::op::*;
        static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _turn = TURN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(match op {
            CREATE_USER_POOL => self.create_pool(ctx, b)?,
            DESCRIBE_USER_POOL => self.describe_pool(ctx, b)?,
            UPDATE_USER_POOL => self.update_pool(ctx, b)?,
            DELETE_USER_POOL => self.delete_pool(ctx, b)?,
            LIST_USER_POOLS => self.list_pools(ctx, b)?,
            SET_USER_POOL_MFA_CONFIG => self.set_mfa_config(ctx, b)?,
            GET_USER_POOL_MFA_CONFIG => self.get_mfa_config(ctx, b)?,
            CREATE_USER_POOL_CLIENT => self.create_client(ctx, b)?,
            DESCRIBE_USER_POOL_CLIENT => self.describe_client(ctx, b)?,
            UPDATE_USER_POOL_CLIENT => self.update_client(ctx, b)?,
            DELETE_USER_POOL_CLIENT => self.delete_client(ctx, b)?,
            LIST_USER_POOL_CLIENTS => self.list_clients(ctx, b)?,
            CREATE_USER_POOL_DOMAIN => self.create_domain(ctx, b)?,
            DESCRIBE_USER_POOL_DOMAIN => self.describe_domain(ctx, b)?,
            DELETE_USER_POOL_DOMAIN => self.delete_domain(ctx, b)?,
            CREATE_RESOURCE_SERVER => self.put_resource_server(ctx, b, false)?,
            UPDATE_RESOURCE_SERVER => self.put_resource_server(ctx, b, true)?,
            DESCRIBE_RESOURCE_SERVER => self.describe_resource_server(ctx, b)?,
            DELETE_RESOURCE_SERVER => self.delete_resource_server(ctx, b)?,
            LIST_RESOURCE_SERVERS => self.list_resource_servers(ctx, b)?,
            CREATE_GROUP => self.put_group(ctx, b, false)?,
            UPDATE_GROUP => self.put_group(ctx, b, true)?,
            GET_GROUP => self.get_group(ctx, b)?,
            DELETE_GROUP => self.delete_group(ctx, b)?,
            LIST_GROUPS => self.list_groups(ctx, b)?,
            LIST_USERS_IN_GROUP => self.list_users_in_group(ctx, b)?,
            ADMIN_ADD_USER_TO_GROUP => self.membership(ctx, b, true)?,
            ADMIN_REMOVE_USER_FROM_GROUP => self.membership(ctx, b, false)?,
            ADMIN_LIST_GROUPS_FOR_USER => self.groups_for_user(ctx, b)?,
            ADMIN_GET_USER => self.admin_get_user(ctx, b)?,
            ADMIN_DELETE_USER => self.admin_delete_user(ctx, b)?,
            ADMIN_SET_USER_PASSWORD => self.admin_set_password(ctx, b)?,
            ADMIN_ENABLE_USER => self.admin_enable(ctx, b, true)?,
            ADMIN_DISABLE_USER => self.admin_enable(ctx, b, false)?,
            ADMIN_UPDATE_USER_ATTRIBUTES => self.admin_update_attributes(ctx, b)?,
            ADMIN_DELETE_USER_ATTRIBUTES => self.admin_delete_attributes(ctx, b)?,
            ADMIN_USER_GLOBAL_SIGN_OUT => self.admin_sign_out(ctx, b)?,
            ADMIN_SET_USER_MFA_PREFERENCE => self.admin_mfa_preference(ctx, b)?,
            LIST_USERS => self.list_users(ctx, b)?,
            GET_USER => self.get_user(ctx, b)?,
            CHANGE_PASSWORD => self.change_password(ctx, b)?,
            UPDATE_USER_ATTRIBUTES => self.update_attributes(ctx, b)?,
            DELETE_USER => self.delete_user(ctx, b)?,
            DELETE_USER_ATTRIBUTES => self.delete_attributes(ctx, b)?,
            GLOBAL_SIGN_OUT => self.global_sign_out(ctx, b)?,
            REVOKE_TOKEN => self.revoke_token(ctx, b)?,
            ASSOCIATE_SOFTWARE_TOKEN => self.associate_totp(ctx, b)?,
            VERIFY_SOFTWARE_TOKEN => self.verify_totp(ctx, b)?,
            SET_USER_MFA_PREFERENCE => self.mfa_preference(ctx, b)?,
            ADD_CUSTOM_ATTRIBUTES => self.add_custom_attributes(ctx, b)?,
            CONFIRM_DEVICE => self.device_op(ctx, b, false, "ConfirmDevice")?,
            GET_DEVICE => self.device_op(ctx, b, false, "GetDevice")?,
            LIST_DEVICES => self.device_op(ctx, b, false, "ListDevices")?,
            FORGET_DEVICE => self.device_op(ctx, b, false, "ForgetDevice")?,
            UPDATE_DEVICE_STATUS => self.device_op(ctx, b, false, "UpdateDeviceStatus")?,
            ADMIN_GET_DEVICE => self.device_op(ctx, b, true, "GetDevice")?,
            ADMIN_LIST_DEVICES => self.device_op(ctx, b, true, "ListDevices")?,
            ADMIN_FORGET_DEVICE => self.device_op(ctx, b, true, "ForgetDevice")?,
            ADMIN_UPDATE_DEVICE_STATUS => self.device_op(ctx, b, true, "UpdateDeviceStatus")?,
            CREATE_IDENTITY_PROVIDER => self.put_provider(ctx, b, false)?,
            UPDATE_IDENTITY_PROVIDER => self.put_provider(ctx, b, true)?,
            DESCRIBE_IDENTITY_PROVIDER => self.describe_provider(ctx, b)?,
            DELETE_IDENTITY_PROVIDER => self.delete_provider(ctx, b)?,
            LIST_IDENTITY_PROVIDERS => self.list_providers(ctx, b)?,
            GET_IDENTITY_PROVIDER_BY_IDENTIFIER => self.provider_by_identifier(ctx, b)?,
            ADMIN_LINK_PROVIDER_FOR_USER => self.link_provider(ctx, b, true)?,
            ADMIN_DISABLE_PROVIDER_FOR_USER => self.link_provider(ctx, b, false)?,
            SET_UI_CUSTOMIZATION => self.set_ui(ctx, b)?,
            GET_UI_CUSTOMIZATION => self.get_ui(ctx, b)?,
            TAG_RESOURCE => self.tags(ctx, b, "TagResource")?,
            UNTAG_RESOURCE => self.tags(ctx, b, "UntagResource")?,
            LIST_TAGS_FOR_RESOURCE => self.tags(ctx, b, "ListTagsForResource")?,
            VERIFY_USER_ATTRIBUTE => self.verify_attribute(ctx, b)?,
            _ => return Err(CloudError::not_implemented(&ctx.service, &ctx.op)),
        })
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Cognito {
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
        use gen::op::*;
        let b = &input.body;
        let out: Value = match op {
            JWKS | OPENID_CONFIGURATION | AUTHORIZE | TOKEN | USER_INFO | REVOKE | LOGIN_PAGE
            | LOGIN | LOGOUT => return self.oauth(ctx, op, &input).await,
            ADMIN_CREATE_USER => self.admin_create_user(ctx, b).await?,
            ADMIN_CONFIRM_SIGN_UP => self.admin_confirm(ctx, b).await?,
            ADMIN_RESET_USER_PASSWORD => self.admin_reset_password(ctx, b).await?,
            SIGN_UP => self.sign_up(ctx, b).await?,
            CONFIRM_SIGN_UP => self.confirm_sign_up(ctx, b).await?,
            RESEND_CONFIRMATION_CODE => self.resend_code(ctx, b).await?,
            FORGOT_PASSWORD => self.forgot_password(ctx, b).await?,
            CONFIRM_FORGOT_PASSWORD => self.confirm_forgot_password(ctx, b).await?,
            INITIATE_AUTH => self.initiate_auth(ctx, b, false).await?,
            ADMIN_INITIATE_AUTH => self.initiate_auth(ctx, b, true).await?,
            RESPOND_TO_AUTH_CHALLENGE => self.respond(ctx, b, false).await?,
            ADMIN_RESPOND_TO_AUTH_CHALLENGE => self.respond(ctx, b, true).await?,
            GET_USER_ATTRIBUTE_VERIFICATION_CODE => self.attribute_code(ctx, b).await?,
            GET_TOKENS_FROM_REFRESH_TOKEN => self.tokens_from_refresh_token(ctx, b).await?,
            _ => self.stored(ctx, op, b)?,
        };
        Ok(OpOutput::json(match out {
            Value::Null => json!({}),
            v => v,
        }))
    }
}
