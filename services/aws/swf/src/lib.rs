#![forbid(unsafe_code)]

//! Amazon Simple Workflow Service: deciders and workers poll for tasks, and every step is an
//! event in the execution's history.

#[path = "../gen/mod.rs"]
pub mod gen;

mod decide;
mod executions;
mod registry;
mod state;
mod util;
mod world;

use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    Scope, ServiceFacade, ServiceManifest, Store,
};
use serde_json::{json, Value};
use state::{Config, Type};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use util::R;
use world::Stores;

/// How long a poll with no task is held (AWS holds 60 seconds).
const POLL: Duration = Duration::from_secs(5);
const POLL_STEP: Duration = Duration::from_millis(50);

pub struct Swf {
    pub(crate) host: Host,
    pub(crate) stores: Stores,
    /// Taken around every operation: they read, change and write whole executions.
    lock: Mutex<()>,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Swf {
        host: host.clone(),
        stores: Stores {
            domains: Store::new(host.state.clone(), "swf-domains"),
            types: Store::new(host.state.clone(), "swf-types"),
            executions: Store::new(host.state.clone(), "swf-executions"),
        },
        lock: Mutex::new(()),
    })
}

pub(crate) fn scope(ctx: &RequestContext) -> (String, String) {
    match &ctx.scope {
        Scope::Aws { account, region } => (account.clone(), region.clone()),
        _ => ("000000000000".into(), "us-east-1".into()),
    }
}

/// A list of at most five tags on an execution.
pub(crate) fn tags(v: &Value) -> R<Vec<String>> {
    let list = match v {
        Value::Null => return Ok(Vec::new()),
        Value::Array(a) => a,
        _ => return Err(util::invalid("tagList must be a list")),
    };
    let out: Vec<String> = list
        .iter()
        .filter_map(Value::as_str)
        .filter(|t| t.chars().count() <= 256)
        .map(str::to_string)
        .collect();
    if out.len() != list.len() || out.len() > 5 {
        return Err(util::invalid(
            "tagList holds at most 5 strings of at most 256 characters",
        ));
    }
    Ok(out)
}

/// The setting neither a request nor the workflow type gives.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Missing {
    TaskList,
    ExecutionTimeout,
    TaskTimeout,
    ChildPolicy,
}

impl Missing {
    pub fn member(self) -> &'static str {
        match self {
            Missing::TaskList => "defaultTaskList",
            Missing::ExecutionTimeout => "defaultExecutionStartToCloseTimeout",
            Missing::TaskTimeout => "defaultTaskStartToCloseTimeout",
            Missing::ChildPolicy => "defaultChildPolicy",
        }
    }

    pub fn cause(self) -> &'static str {
        match self {
            Missing::TaskList => "DEFAULT_TASK_LIST_UNDEFINED",
            Missing::ExecutionTimeout => "DEFAULT_EXECUTION_START_TO_CLOSE_TIMEOUT_UNDEFINED",
            Missing::TaskTimeout => "DEFAULT_TASK_START_TO_CLOSE_TIMEOUT_UNDEFINED",
            Missing::ChildPolicy => "DEFAULT_CHILD_POLICY_UNDEFINED",
        }
    }
}

/// The settings of a new execution: what `sent` names, else the type's defaults.
pub(crate) fn config_for(t: &Type, sent: &Value) -> Result<Config, Missing> {
    let pick = |member: &str, default: &str| {
        sent[member]
            .as_str()
            .map(str::to_string)
            .or_else(|| t.default_str(default))
    };
    Ok(Config {
        task_list: sent["taskList"]["name"]
            .as_str()
            .or_else(|| t.defaults.get("TaskList").and_then(|l| l["name"].as_str()))
            .ok_or(Missing::TaskList)?
            .to_string(),
        task_priority: pick("taskPriority", "TaskPriority"),
        execution_timeout: pick(
            "executionStartToCloseTimeout",
            "ExecutionStartToCloseTimeout",
        )
        .ok_or(Missing::ExecutionTimeout)?,
        task_timeout: pick("taskStartToCloseTimeout", "TaskStartToCloseTimeout")
            .ok_or(Missing::TaskTimeout)?,
        child_policy: pick("childPolicy", "ChildPolicy").ok_or(Missing::ChildPolicy)?,
        lambda_role: pick("lambdaRole", "LambdaRole"),
    })
}

impl Swf {
    pub(crate) fn now_ms(&self) -> i64 {
        (self.host.clock.now().unix_timestamp_nanos() / 1_000_000) as i64
    }

    fn locked(&self) -> MutexGuard<'_, ()> {
        self.lock.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn call(&self, ctx: &RequestContext, op: &str, body: &Value) -> R<Value> {
        let _held = self.locked();
        match op {
            "RegisterDomain" => self.register_domain(ctx, body),
            "DescribeDomain" => self.describe_domain(ctx, body),
            "ListDomains" => self.list_domains(ctx, body),
            "DeprecateDomain" => self.set_domain_deprecated(ctx, body, true),
            "UndeprecateDomain" => self.set_domain_deprecated(ctx, body, false),
            "RegisterWorkflowType" => self.register_type(ctx, "workflow", body),
            "DescribeWorkflowType" => self.describe_type(ctx, "workflow", body),
            "ListWorkflowTypes" => self.list_types(ctx, "workflow", body),
            "DeprecateWorkflowType" => self.set_type_deprecated(ctx, "workflow", body, true),
            "UndeprecateWorkflowType" => self.set_type_deprecated(ctx, "workflow", body, false),
            "DeleteWorkflowType" => self.delete_type(ctx, "workflow", body),
            "RegisterActivityType" => self.register_type(ctx, "activity", body),
            "DescribeActivityType" => self.describe_type(ctx, "activity", body),
            "ListActivityTypes" => self.list_types(ctx, "activity", body),
            "DeprecateActivityType" => self.set_type_deprecated(ctx, "activity", body, true),
            "UndeprecateActivityType" => self.set_type_deprecated(ctx, "activity", body, false),
            "DeleteActivityType" => self.delete_type(ctx, "activity", body),
            "TagResource" | "UntagResource" | "ListTagsForResource" => self.tag_op(ctx, op, body),
            "StartWorkflowExecution" => self.start_execution(ctx, body),
            "SignalWorkflowExecution" => self.signal(ctx, body),
            "RequestCancelWorkflowExecution" => self.request_cancel(ctx, body),
            "TerminateWorkflowExecution" => self.terminate(ctx, body),
            "DescribeWorkflowExecution" => self.describe_execution(ctx, body),
            "GetWorkflowExecutionHistory" => self.history(ctx, body),
            "ListOpenWorkflowExecutions" => self.list_executions(ctx, body, true),
            "ListClosedWorkflowExecutions" => self.list_executions(ctx, body, false),
            "CountOpenWorkflowExecutions" => self.count_executions(ctx, body, true),
            "CountClosedWorkflowExecutions" => self.count_executions(ctx, body, false),
            "CountPendingDecisionTasks" => self.count_pending(ctx, body, true),
            "CountPendingActivityTasks" => self.count_pending(ctx, body, false),
            "RespondDecisionTaskCompleted" => self.complete_decision(ctx, body),
            "RespondActivityTaskCompleted"
            | "RespondActivityTaskFailed"
            | "RespondActivityTaskCanceled"
            | "RecordActivityTaskHeartbeat" => self.activity_response(ctx, op, body),
            _ => Err(CloudError::not_implemented(&ctx.service, &ctx.op)),
        }
    }

    /// Asks for a task until there is one or the poll has been held long enough.
    async fn poll(&self, ctx: &RequestContext, body: &Value, decisions: bool) -> R<Value> {
        if decisions && !body["nextPageToken"].is_null() {
            let _held = self.locked();
            return self.next_decision_page(ctx, body);
        }
        let until = tokio::time::Instant::now() + POLL;
        loop {
            let task = {
                let _held = self.locked();
                if decisions {
                    self.decision_task(ctx, body)?
                } else {
                    self.activity_task(ctx, body)?
                }
            };
            match task {
                Some(task) => return Ok(task),
                None if tokio::time::Instant::now() >= until => {
                    return Ok(json!({ "taskToken": "", "startedEventId": 0 }))
                }
                None => tokio::time::sleep(POLL_STEP).await,
            }
        }
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Swf {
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
        let out = match meta.name {
            "PollForDecisionTask" => self.poll(ctx, &input.body, true).await,
            "PollForActivityTask" => self.poll(ctx, &input.body, false).await,
            name => self.call(ctx, name, &input.body),
        }?;
        if out.is_null() {
            return Ok(OpOutput::json(json!({})));
        }
        Ok(OpOutput::json(out))
    }
}
