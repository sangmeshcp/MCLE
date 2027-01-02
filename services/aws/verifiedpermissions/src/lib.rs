#![forbid(unsafe_code)]
//! Amazon Verified Permissions: policy stores, schemas, policies, templates and authorization
//! over the subset of Cedar in [`cedar`].

#[path = "../gen/mod.rs"]
pub mod gen;

mod authz;
mod cedar;
mod identity;
mod schema;
mod stores;

use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    SandboxId, Scope, ServiceFacade, ServiceManifest, Store,
};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex, MutexGuard};
use time::format_description::well_known::Rfc3339;

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let store = |ns| Store::new(host.state.clone(), ns);
    Arc::new(Avp {
        host: host.clone(),
        stores: store("avp-stores"),
        policies: store("avp-policies"),
        templates: store("avp-templates"),
        sources: store("avp-identity-sources"),
        aliases: store("avp-aliases"),
        lock: Mutex::new(()),
    })
}

/// Stores are keyed `{account}/{region}/{storeId}`; their policies and templates
/// `.../{storeId}/{id}`.
pub(crate) struct Avp {
    pub host: Host,
    pub stores: Store<Value>,
    pub policies: Store<Value>,
    pub templates: Store<Value>,
    pub sources: Store<Value>,
    pub aliases: Store<Value>,
    lock: Mutex<()>,
}

pub(crate) struct Place {
    pub sb: SandboxId,
    pub account: String,
    pub region: String,
}

impl Place {
    fn of(ctx: &RequestContext) -> Place {
        let (account, region) = match &ctx.scope {
            Scope::Aws { account, region } => (account.clone(), region.clone()),
            _ => ("000000000000".into(), "us-east-1".into()),
        };
        Place {
            sb: ctx.sandbox.clone(),
            account,
            region,
        }
    }

    pub fn key(&self, rest: &str) -> String {
        format!("{}/{}/{rest}", self.account, self.region)
    }

    pub fn arn(&self, store: &str) -> String {
        format!(
            "arn:aws:verifiedpermissions::{}:policy-store/{store}",
            self.account
        )
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Avp {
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
        let place = Place::of(ctx);
        let mut body = input.body.clone();
        // An alias may stand for the store's id, except where the alias itself is managed.
        let named = text(&body["policyStoreId"]).to_string();
        if named.starts_with(identity::ALIAS_PREFIX) && meta.name != "CreatePolicyStoreAlias" {
            body["policyStoreId"] = json!(self.aliased(&place, &named)?);
        }
        let b = &body;
        match meta.name {
            "CreatePolicyStore" => self.create_store(&place, b),
            "GetPolicyStore" => self.get_store(&place, b),
            "ListPolicyStores" => self.list_stores(&place, b),
            "UpdatePolicyStore" => self.update_store(&place, b),
            "DeletePolicyStore" => self.delete_store(&place, b),
            "TagResource" => self.tag(&place, b),
            "UntagResource" => self.untag(&place, b),
            "ListTagsForResource" => self.list_tags(&place, b),
            "PutSchema" => self.put_schema(&place, b),
            "GetSchema" => self.get_schema(&place, b),
            "CreatePolicy" => self.create_policy(&place, b),
            "GetPolicy" => self.get_policy(&place, b),
            "BatchGetPolicy" => self.batch_get_policy(&place, b),
            "ListPolicies" => self.list_policies(&place, b),
            "UpdatePolicy" => self.update_policy(&place, b),
            "DeletePolicy" => self.delete_policy(&place, b),
            "CreatePolicyTemplate" => self.create_template(&place, b),
            "GetPolicyTemplate" => self.get_template(&place, b),
            "ListPolicyTemplates" => self.list_templates(&place, b),
            "UpdatePolicyTemplate" => self.update_template(&place, b),
            "DeletePolicyTemplate" => self.delete_template(&place, b),
            "IsAuthorized" => self.is_authorized(&place, b),
            "BatchIsAuthorized" => self.batch_is_authorized(&place, b),
            "IsAuthorizedWithToken" => self.is_authorized_with_token(&place, b),
            "BatchIsAuthorizedWithToken" => self.batch_is_authorized_with_token(&place, b),
            "CreateIdentitySource" => self.create_source(&place, b),
            "GetIdentitySource" => self.get_source(&place, b),
            "ListIdentitySources" => self.list_sources(&place, b),
            "UpdateIdentitySource" => self.update_source(&place, b),
            "DeleteIdentitySource" => self.delete_source(&place, b),
            "CreatePolicyStoreAlias" => self.create_alias(&place, b),
            "GetPolicyStoreAlias" => self.get_alias(&place, b),
            "ListPolicyStoreAliases" => self.list_aliases(&place, b),
            "DeletePolicyStoreAlias" => self.delete_alias(&place, b),
            name => Err(CloudError::not_implemented("verifiedpermissions", name)),
        }
        .map(OpOutput::json)
    }
}

pub(crate) fn invalid(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("ValidationException")
}

pub(crate) fn missing(kind: &str, id: &str) -> CloudError {
    CloudError::not_found(format!("{kind} {id} does not exist"))
        .with_code("ResourceNotFoundException")
}

pub(crate) fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

/// A page of `items`, sorted by key; the token is the last key returned.
pub(crate) fn page(
    b: &Value,
    member: &str,
    items: Vec<(String, Value)>,
) -> Result<Value, CloudError> {
    let size = match &b["maxResults"] {
        Value::Null => 10,
        v => v
            .as_u64()
            .filter(|n| (1..=50).contains(n))
            .ok_or_else(|| invalid("maxResults must be from 1 to 50"))? as usize,
    };
    let after = text(&b["nextToken"]);
    let mut rest = items.into_iter().filter(|(k, _)| k.as_str() > after);
    let mut out = Vec::new();
    let mut last = None;
    for (k, v) in rest.by_ref().take(size) {
        last = Some(k);
        out.push(v);
    }
    let mut body = json!({ member: out });
    if let (Some(_), Some(last)) = (rest.next(), last) {
        body["nextToken"] = json!(last);
    }
    Ok(body)
}

/// The members `names` of a record that are present.
pub(crate) fn pick(record: &Value, names: &[&str]) -> Value {
    let mut out = json!({});
    for name in names {
        if !record[*name].is_null() {
            out[*name] = record[*name].clone();
        }
    }
    out
}

impl Avp {
    pub(crate) fn now(&self) -> String {
        let now = self.host.clock.now();
        now.replace_nanosecond(0)
            .unwrap_or(now)
            .format(&Rfc3339)
            .unwrap_or_default()
    }

    pub(crate) fn new_id(&self) -> String {
        self.host.ids.alnum(22)
    }

    pub(crate) fn lock(&self) -> MutexGuard<'_, ()> {
        self.lock.lock().unwrap_or_else(|p| p.into_inner())
    }
}
