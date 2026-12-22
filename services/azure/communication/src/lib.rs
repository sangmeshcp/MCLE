#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_azure::sas::key;
use mcle_cloud_azure::shaper::arm_id;
use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_engine_mail::{acs, MailEngine};
use mcle_sdk::{
    Body, CloudAdapter, CloudError, CrudVerb, Host, Inspector, OpId, OpInput, OpMeta, OpOutput,
    RequestContext, RouteTable, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

const SERVICE: &str = "service";
const DOMAIN: &str = "domain";

/// ARM records; a created domain also becomes a sending identity of the data plane.
pub struct Communication {
    generic: GenericCrudFacade,
    mail: MailEngine,
    host: Host,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    Arc::new(Communication {
        generic: GenericCrudFacade::new(
            host,
            &gen::MANIFEST,
            &gen::ROUTES,
            &gen::OPS,
            &gen::CRUD_RESOURCES,
            shaper,
        ),
        mail: MailEngine::new(host),
        host: host.clone(),
    })
}

fn not_found(what: &str) -> CloudError {
    CloudError::not_found(format!("The Resource '{what}' was not found."))
        .with_code("ResourceNotFound")
}

fn last(id: &str) -> &str {
    id.rsplit('/').next().unwrap_or_default()
}

fn keys(id: &str) -> Value {
    let name = last(id).to_ascii_lowercase();
    let (primary, secondary) = (key(id, 1), key(id, 2));
    let connection =
        |k: &str| format!("endpoint=https://{name}.communication.azure.com/;accesskey={k}");
    json!({
        "primaryKey": primary,
        "secondaryKey": secondary,
        "primaryConnectionString": connection(&primary),
        "secondaryConnectionString": connection(&secondary),
    })
}

impl Communication {
    /// Fills what the service assigns to a domain and registers it as a sender.
    fn domain_saved(
        &self,
        ctx: &RequestContext,
        id: &str,
        out: &mut OpOutput,
    ) -> Result<(), CloudError> {
        let engine = self.generic.engine();
        let Some(record) = engine.get(&ctx.sandbox, DOMAIN, &id.to_ascii_lowercase()) else {
            return Ok(());
        };
        let mut body = record.body.clone();
        if body["properties"]["fromSenderDomain"].is_null() {
            let managed = body["properties"]["domainManagement"] == "AzureManaged";
            let domain = if managed {
                format!("{}.azurecomm.net", self.host.ids.uuid())
            } else {
                last(id).to_string()
            };
            let verified = json!({"status": "Verified", "errorCode": ""});
            body["properties"]["fromSenderDomain"] = domain.clone().into();
            body["properties"]["mailFromSenderDomain"] = domain.into();
            body["properties"]["verificationStates"] = json!({
                "Domain": verified, "SPF": verified, "DKIM": verified, "DKIM2": verified,
            });
            body["properties"]["verificationRecords"] = json!({});
            engine.replace(&ctx.sandbox, record, body.clone())?;
        }
        let domain = body["properties"]["fromSenderDomain"]
            .as_str()
            .unwrap_or_default();
        acs::add_domain(&self.mail, &ctx.sandbox, domain, id);
        if let Body::Json(v) = &mut out.body {
            for k in [
                "fromSenderDomain",
                "mailFromSenderDomain",
                "verificationStates",
                "verificationRecords",
            ] {
                v["properties"][k] = body["properties"][k].clone();
            }
        }
        Ok(())
    }

    fn name_available(&self, ctx: &RequestContext, input: &OpInput) -> Value {
        let name = input.body["name"].as_str().unwrap_or_default();
        let taken = self
            .generic
            .engine()
            .list(&ctx.sandbox, SERVICE, "")
            .iter()
            .any(|r| last(&r.id).eq_ignore_ascii_case(name));
        if taken {
            json!({"nameAvailable": false, "reason": "AlreadyExists",
                   "message": "The specified name is already in use."})
        } else {
            json!({"nameAvailable": true})
        }
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Communication {
    fn manifest(&self) -> &'static ServiceManifest {
        &gen::MANIFEST
    }
    fn routes(&self) -> &'static RouteTable {
        &gen::ROUTES
    }
    fn ops(&self) -> &'static [OpMeta] {
        &gen::OPS
    }
    fn inspector(&self) -> Option<&dyn Inspector> {
        Some(&self.mail)
    }

    async fn dispatch(
        &self,
        ctx: &RequestContext,
        op: OpId,
        input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let meta = self.op_meta(op);
        match meta.name {
            "CommunicationServices_CheckNameAvailability" => {
                return Ok(OpOutput::json(self.name_available(ctx, &input)));
            }
            "CommunicationServices_ListKeys" | "CommunicationServices_RegenerateKey" => {
                let id = arm_id(&input.path);
                let service = id.rsplit_once('/').map_or(id.as_str(), |(s, _)| s);
                self.generic
                    .engine()
                    .get(&ctx.sandbox, SERVICE, &service.to_ascii_lowercase())
                    .ok_or_else(|| not_found(last(service)))?;
                return Ok(OpOutput::json(keys(service)));
            }
            _ => {}
        }
        let binding = meta
            .crud
            .ok_or_else(|| CloudError::not_implemented("communication", meta.name))?;
        let id = arm_id(&input.path);
        let writes = matches!(binding.verb, CrudVerb::Upsert | CrudVerb::Update);
        let properties = &input.body["properties"];
        if writes && !(properties.is_null() || properties.is_object()) {
            return Err(CloudError::invalid("properties must be an object.")
                .with_code("InvalidRequestContent"));
        }
        if binding.resource == DOMAIN && writes {
            let parent = id
                .to_ascii_lowercase()
                .rsplit_once("/domains/")
                .map(|(p, _)| p.to_string())
                .unwrap_or_default();
            self.generic
                .engine()
                .get(&ctx.sandbox, "email", &parent)
                .ok_or_else(|| not_found(last(&parent)))?;
        }
        let gone = (binding.resource == DOMAIN && binding.verb == CrudVerb::Delete)
            .then(|| {
                self.generic
                    .engine()
                    .get(&ctx.sandbox, DOMAIN, &id.to_ascii_lowercase())
            })
            .flatten();
        let mut out = self.generic.serve(ctx, meta, input).await?;
        if binding.resource == DOMAIN && writes {
            self.domain_saved(ctx, &id, &mut out)?;
        }
        if let Some(domain) = gone.and_then(|r| {
            r.body["properties"]["fromSenderDomain"]
                .as_str()
                .map(str::to_string)
        }) {
            acs::remove_domain(&self.mail, &ctx.sandbox, &domain);
        }
        Ok(out)
    }
}
