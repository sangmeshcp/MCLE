//! Identity Platform, as Firebase Authentication uses it: the client `accounts:*` calls, the
//! project-level admin calls, the Secure Token refresh exchange and the Auth emulator's routes.

#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

mod accounts;
mod tokens;

use mcle_engine_directory::{Directory, DirectoryError};
use mcle_engine_mail::MailEngine;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest, Store,
};
use serde_json::{json, Value};
use std::sync::Arc;

pub struct IdentityToolkit {
    host: Host,
    dir: Directory,
    mail: MailEngine,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(IdentityToolkit {
        host: host.clone(),
        dir: Directory::new(host),
        mail: MailEngine::new(host),
    })
}

type Result<T> = std::result::Result<T, CloudError>;

/// Identity Platform reports a failure as a fixed code in the message.
fn fail(code: &str) -> CloudError {
    CloudError::invalid(code)
}

#[allow(clippy::needless_pass_by_value)]
fn directory(e: DirectoryError) -> CloudError {
    match e {
        DirectoryError::UserNotFound => fail("USER_NOT_FOUND"),
        DirectoryError::UserExists => fail("DUPLICATE_LOCAL_ID"),
        DirectoryError::CodeExpired => fail("EXPIRED_OOB_CODE"),
        _ => fail("INTERNAL_ERROR"),
    }
}

fn valid_project(p: &str) -> bool {
    !p.is_empty()
        && p.len() <= 63
        && p.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

impl IdentityToolkit {
    /// The project a call is about: the one in its path, the one it names, or the configured
    /// default, which is what the Auth emulator's `--project` is.
    fn project(input: &OpInput) -> Result<String> {
        let named = input
            .param("projectsId")
            .or_else(|| input.param("targetProjectId"))
            .or_else(|| input.body["targetProjectId"].as_str())
            .map(str::to_string)
            .or_else(|| std::env::var("MCLE_FIREBASE_PROJECT").ok())
            .unwrap_or_else(|| mcle_cloud_gcp::DEFAULT_PROJECT.to_string());
        if !valid_project(&named) {
            return Err(fail("INVALID_PROJECT_ID"));
        }
        Ok(named)
    }
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for IdentityToolkit {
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
        if op == JWKS {
            return Ok(OpOutput::json(tokens::jwks(&ctx.sandbox)));
        }
        let project = Self::project(&input)?;
        let out = match op {
            ACCOUNTS_SIGN_UP => self.sign_up(ctx, &project, &input.body)?,
            ACCOUNTS_SIGN_IN_WITH_PASSWORD => self.sign_in(ctx, &project, &input.body)?,
            ACCOUNTS_LOOKUP => self.lookup_self(ctx, &project, &input.body)?,
            ACCOUNTS_UPDATE => self.update_self(ctx, &project, &input.body)?,
            ACCOUNTS_DELETE => self.delete_self(ctx, &project, &input.body)?,
            ACCOUNTS_SEND_OOB_CODE => self.send_oob(ctx, &project, &input.body, false)?,
            ACCOUNTS_RESET_PASSWORD => self.reset_password(ctx, &project, &input.body)?,
            PROJECTS_ACCOUNTS => self.admin_create(ctx, &project, &input.body)?,
            PROJECTS_ACCOUNTS_LOOKUP => self.admin_lookup(ctx, &project, &input.body)?,
            PROJECTS_ACCOUNTS_UPDATE => self.admin_update(ctx, &project, &input.body)?,
            PROJECTS_ACCOUNTS_DELETE => self.admin_delete(ctx, &project, &input.body)?,
            PROJECTS_ACCOUNTS_BATCH_GET => self.batch_get(ctx, &project, &input)?,
            PROJECTS_ACCOUNTS_BATCH_DELETE => self.batch_delete(ctx, &project, &input.body)?,
            PROJECTS_ACCOUNTS_SEND_OOB_CODE => self.send_oob(ctx, &project, &input.body, true)?,
            TOKEN => self.refresh(ctx, &project, &input.body)?,
            EMULATOR_CLEAR_ACCOUNTS => self.clear(ctx, &project)?,
            EMULATOR_OOB_CODES => {
                let codes: Vec<Value> = Store::new(self.host.state.clone(), accounts::OOB)
                    .list(&ctx.sandbox, &format!("{project}/"))
                    .into_iter()
                    .map(|(_, v): (String, Value)| v)
                    .collect();
                json!({ "oobCodes": codes })
            }
            _ => return Err(CloudError::not_implemented(&ctx.service, &ctx.op)),
        };
        Ok(OpOutput::json(out))
    }
}
