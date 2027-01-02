//! AWS CloudFormation: templates deployed by the stack engine, every resource created through
//! the services' own operations.

#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

mod api;
mod dynamic;
mod pattern;
mod registry;
mod sam;
mod stacksets;
mod template;
pub mod types;
mod yaml;

use mcle_engine_stack::{Loader, Stack, StackEngine, StackError, Template};
use mcle_sdk::{
    CloudAdapter, CloudError, CloudId, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext,
    RouteTable, SandboxId, Scope, ServiceFacade, ServiceManifest,
};
use serde_json::{Map, Value};
use std::sync::{Arc, OnceLock, Weak};

const NS: &str = "http://cloudformation.amazonaws.com/doc/2010-05-15/";

/// Binds a stored stack's template to its arguments and the exports it can see.
#[derive(Default)]
struct CfnLoader {
    engine: OnceLock<Weak<StackEngine>>,
}

impl Loader for CfnLoader {
    fn stack_type(&self) -> &'static str {
        "AWS::CloudFormation::Stack"
    }

    fn load(&self, sandbox: &SandboxId, stack: &Stack) -> Result<Arc<dyn Template>, StackError> {
        let body = stack.source["body"].as_str().unwrap_or_default();
        let parsed = template::parse(body)?;
        let scope = stack
            .scope
            .clone()
            .ok_or_else(|| StackError::new("the stack has no account and region"))?;
        let Scope::Aws { account, region } = &scope else {
            return Err(StackError::new("not an AWS stack"));
        };
        let exports = self
            .engine
            .get()
            .and_then(Weak::upgrade)
            .map(|e| e.exports(sandbox, &scope))
            .unwrap_or_default()
            .into_iter()
            .filter(|(_, (_, by))| by != &stack.id)
            .map(|(name, (value, _))| (name, types::text(&value)))
            .collect();
        let values = stack.source["values"]
            .as_object()
            .cloned()
            .unwrap_or_else(Map::new)
            .into_iter()
            .collect();
        let bound = template::Scope {
            account: account.clone(),
            region: region.clone(),
            stack_id: stack.id.clone(),
            stack_name: stack.name.clone(),
            notification_arns: Vec::new(),
            parameters: values,
            exports,
        };
        Ok(Arc::new(template::CfnTemplate::new(&parsed, bound)?))
    }
}

struct CloudFormation {
    host: Host,
    engine: Arc<StackEngine>,
}

impl CloudFormation {
    fn custom_response(&self, input: &OpInput) -> Result<OpOutput, CloudError> {
        let sandbox: Option<String> = input.param("Sandbox").and_then(|h| {
            let bytes: Option<Vec<u8>> = (0..h.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(h.get(i..i + 2)?, 16).ok())
                .collect();
            String::from_utf8(bytes?).ok()
        });
        let token = input.param("Token").unwrap_or_default();
        let taken = sandbox.is_some_and(|sb| {
            types::custom::respond(&self.host, &SandboxId(sb), token, &input.raw)
        });
        if !taken {
            let mut e = CloudError::access_denied("Request has expired or is not valid")
                .with_code("AccessDenied");
            e.http_status = 403;
            return Err(e);
        }
        Ok(OpOutput {
            status: 200,
            headers: Vec::new(),
            body: mcle_sdk::Body::Empty,
        })
    }
}

pub fn facade(host: &Host, _: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let loader = Arc::new(CfnLoader::default());
    let engine = StackEngine::new(host, CloudId::AWS, "cloudformation", loader.clone());
    let _ = loader.engine.set(Arc::downgrade(&engine));
    types::register(&engine);
    Arc::new(CloudFormation {
        host: host.clone(),
        engine,
    })
}

#[async_trait::async_trait]
impl ServiceFacade for CloudFormation {
    fn manifest(&self) -> &'static ServiceManifest {
        &gen::MANIFEST
    }
    fn routes(&self) -> &'static RouteTable {
        &gen::ROUTES
    }
    fn ops(&self) -> &'static [OpMeta] {
        &gen::OPS
    }

    fn restored(&self, sandboxes: &[SandboxId]) {
        self.engine.restart(sandboxes);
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
        if meta.name == "CustomResourceResponse" {
            return self.custom_response(&input);
        }
        // Stacks left mid-operation by a state import carry on.
        self.engine.resume_pending(&ctx.sandbox);
        let r = api::Request::new(&self.host, &self.engine, ctx, input);
        let value: Value = match meta.name {
            "CreateStack" => r.create_stack().await?,
            "UpdateStack" => r.update_stack().await?,
            "DeleteStack" => r.delete_stack().await?,
            "CancelUpdateStack" => r.cancel_update()?,
            "ContinueUpdateRollback" => r.continue_rollback().await?,
            "UpdateTerminationProtection" => r.termination_protection()?,
            "DescribeStacks" => r.describe_stacks()?,
            "ListStacks" => r.list_stacks()?,
            "DescribeStackEvents" => r.events()?,
            "DescribeStackResource" => r.describe_resource()?,
            "DescribeStackResources" => r.describe_resources()?,
            "ListStackResources" => r.list_resources()?,
            "GetTemplate" => r.get_template()?,
            "GetTemplateSummary" => r.validate_template(true).await?,
            "ValidateTemplate" => r.validate_template(false).await?,
            "CreateChangeSet" => r.create_change_set().await?,
            "DescribeChangeSet" => r.describe_change_set()?,
            "ExecuteChangeSet" => r.execute_change_set().await?,
            "DeleteChangeSet" => r.delete_change_set()?,
            "ListChangeSets" => r.list_change_sets()?,
            "ListExports" => r.list_exports()?,
            "ListImports" => r.list_imports()?,
            "CreateStackSet" => r.create_stack_set().await?,
            "UpdateStackSet" => r.update_stack_set().await?,
            "DeleteStackSet" => r.delete_stack_set()?,
            "DescribeStackSet" => r.describe_stack_set()?,
            "ListStackSets" => r.list_stack_sets()?,
            "CreateStackInstances" => r.stack_instances(false).await?,
            "UpdateStackInstances" => r.stack_instances(true).await?,
            "DeleteStackInstances" => r.delete_stack_instances().await?,
            "DescribeStackInstance" => r.describe_stack_instance()?,
            "ListStackInstances" => r.list_stack_instances()?,
            "DescribeStackSetOperation" => r.describe_stack_set_operation()?,
            "ListStackSetOperations" => r.list_stack_set_operations()?,
            "ListStackSetOperationResults" => r.list_stack_set_operation_results()?,
            "RegisterType" => r.register_type()?,
            "DeregisterType" => r.deregister_type()?,
            "DescribeType" => r.describe_type()?,
            "DescribeTypeRegistration" => r.describe_type_registration()?,
            "ListTypeRegistrations" => r.list_type_registrations()?,
            "ListTypeVersions" => r.list_type_versions()?,
            "ListTypes" => r.list_types()?,
            "SetTypeDefaultVersion" => r.set_type_default_version()?,
            _ => return Err(CloudError::not_implemented(&ctx.service, &ctx.op)),
        };
        Ok(mcle_cloud_aws::query::render(
            meta.name,
            NS,
            &ctx.request_id,
            &value,
        ))
    }
}
