//! Map Runs and redrive, as the API shows them.

use crate::history::seconds;
use crate::map::{Counts, MapRun, RunStatus};
use crate::{error, is_express, page, required, status_name, StepFunctions};
use mcle_engine_workflow::{Execution, RedriveError, Status};
use mcle_sdk::{CloudError, RequestContext};
use serde_json::{json, Value};

/// Executions can be redriven this long after they end.
const REDRIVE_DAYS_MS: i64 = 14 * 24 * 3600 * 1000;
/// Redrive refuses an execution this close to the history limit.
const MAX_EVENTS: u64 = 24_999;

/// `redriveStatus` and, when it is not `REDRIVABLE`, why.
pub fn redrivable(x: &Execution) -> (&'static str, Option<&'static str>) {
    let why = match x.status {
        Status::Running => "Execution is RUNNING and cannot be redriven",
        Status::Succeeded => "Execution is SUCCEEDED and cannot be redriven",
        _ if is_express(x) => "Express executions cannot be redriven",
        _ if !x.info.meta["mapRunArn"].is_null() => {
            "Child workflow executions are redriven with their parent"
        }
        _ if x.events >= MAX_EVENTS => "Execution history event limit exceeded",
        _ => return ("REDRIVABLE", None),
    };
    ("NOT_REDRIVABLE", Some(why))
}

fn counts(c: Counts, written: u64) -> Value {
    json!({
        "pending": c.pending, "running": c.running, "succeeded": c.succeeded,
        "failed": c.failed, "timedOut": c.timed_out, "aborted": c.aborted,
        "total": c.total(), "resultsWritten": written,
    })
}

impl StepFunctions {
    pub(crate) fn redrive(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let x = self.execution(ctx, body)?;
        let refused = |why: &str| {
            error(
                "ExecutionNotRedrivable",
                format!("Execution Not Redrivable: {why}"),
            )
        };
        if let (_, Some(why)) = redrivable(&x) {
            return Err(refused(why));
        }
        let now = self.now();
        if x.stop_ms.is_some_and(|s| now - s > REDRIVE_DAYS_MS) {
            return Err(refused("Execution redrivable period exceeded"));
        }
        let count = x.info.meta["redriveCount"].as_u64().unwrap_or(0) + 1;
        let mut meta = x.info.meta.clone();
        meta["redriveCount"] = json!(count);
        meta["redriveMs"] = json!(now);
        match self.engine.redrive(
            &ctx.sandbox,
            &x.info.id,
            meta,
            json!({ "redriveCount": count }),
        ) {
            Ok(_) => Ok(json!({ "redriveDate": seconds(now) })),
            Err(RedriveError::TooManyRunning) => Err(error(
                "ExecutionLimitExceeded",
                "MCLE: too many executions are running in this sandbox (100)",
            )),
            Err(RedriveError::NotRedrivable) => Err(refused("there is nothing to redrive from")),
        }
    }

    fn map_run(&self, ctx: &RequestContext, body: &Value) -> Result<MapRun, CloudError> {
        let arn = required(body, "mapRunArn")?;
        let mut run = self
            .runs
            .get(&ctx.sandbox, arn)
            .ok_or_else(|| error("ResourceNotFound", format!("Resource Not Found: '{arn}'")))?;
        self.settle(ctx, &mut run);
        Ok(run)
    }

    /// A run whose parent ended without it was aborted.
    fn settle(&self, ctx: &RequestContext, run: &mut MapRun) {
        let parent = self.engine.get(&ctx.sandbox, &run.execution);
        if run.status == RunStatus::Running && parent.is_none_or(|p| p.status != Status::Running) {
            self.runs.abort(&ctx.sandbox, &self.engine, run, self.now());
        }
    }

    pub(crate) fn abort_map_runs(&self, ctx: &RequestContext, execution: &str) {
        for mut run in self.runs.of_execution(&ctx.sandbox, execution) {
            self.settle(ctx, &mut run);
        }
    }

    pub(crate) fn describe_map_run(
        &self,
        ctx: &RequestContext,
        body: &Value,
    ) -> Result<Value, CloudError> {
        let run = self.map_run(ctx, body)?;
        let (items, executions) = self.runs.counts(&ctx.sandbox, &self.engine, &run);
        let mut o = json!({
            "mapRunArn": run.arn,
            "executionArn": run.execution,
            "status": run.status.name(),
            "startDate": seconds(run.start_ms),
            "maxConcurrency": run.max_concurrency,
            "toleratedFailurePercentage": run.tolerated_percentage.unwrap_or(0.0),
            "toleratedFailureCount": run.tolerated_count.unwrap_or(0),
            "itemCounts": counts(items, run.results_written),
            "executionCounts": counts(executions, run.results_written.min(executions.total())),
            "redriveCount": run.redrive_count,
        });
        if let Some(stop) = run.stop_ms {
            o["stopDate"] = seconds(stop);
        }
        if let Some(at) = run.redrive_ms {
            o["redriveDate"] = seconds(at);
        }
        Ok(o)
    }

    pub(crate) fn list_map_runs(
        &self,
        ctx: &RequestContext,
        body: &Value,
    ) -> Result<Value, CloudError> {
        let x = self.execution(ctx, body)?;
        let items = self
            .runs
            .of_execution(&ctx.sandbox, &x.info.id)
            .into_iter()
            .map(|mut run| {
                self.settle(ctx, &mut run);
                let mut o = json!({
                    "executionArn": run.execution,
                    "mapRunArn": run.arn,
                    "stateMachineArn": run.state_machine,
                    "startDate": seconds(run.start_ms),
                });
                if let Some(stop) = run.stop_ms {
                    o["stopDate"] = seconds(stop);
                }
                o
            })
            .collect();
        page(items, body, "mapRuns")
    }

    pub(crate) fn update_map_run(
        &self,
        ctx: &RequestContext,
        body: &Value,
    ) -> Result<Value, CloudError> {
        let mut run = self.map_run(ctx, body)?;
        let invalid = |m: &str| error("ValidationException", m);
        if run.status != RunStatus::Running {
            return Err(invalid("Only a running Map Run can be updated"));
        }
        if let Some(v) = body.get("maxConcurrency").filter(|v| !v.is_null()) {
            run.max_concurrency = v.as_u64().ok_or_else(|| invalid("maxConcurrency"))?;
        }
        if let Some(v) = body.get("toleratedFailureCount").filter(|v| !v.is_null()) {
            run.tolerated_count = Some(v.as_u64().ok_or_else(|| invalid("toleratedFailureCount"))?);
        }
        if let Some(v) = body
            .get("toleratedFailurePercentage")
            .filter(|v| !v.is_null())
        {
            let p = v.as_f64().filter(|p| (0.0..=100.0).contains(p));
            run.tolerated_percentage =
                Some(p.ok_or_else(|| invalid("toleratedFailurePercentage"))?);
        }
        self.runs.put(&ctx.sandbox, &run);
        Ok(json!({}))
    }

    pub(crate) fn list_children(
        &self,
        ctx: &RequestContext,
        arn: &str,
        body: &Value,
    ) -> Result<Value, CloudError> {
        let run = self.map_run(ctx, &json!({ "mapRunArn": arn }))?;
        let filter = body["statusFilter"].as_str();
        let mut all = self.engine.list(&ctx.sandbox);
        all.retain(|x| {
            x.info.meta["mapRunArn"] == run.arn.as_str()
                && filter.is_none_or(|f| status_name(x.status) == f)
        });
        all.sort_by(|a, b| (b.info.start_ms, &b.info.id).cmp(&(a.info.start_ms, &a.info.id)));
        let items = all
            .iter()
            .map(|x| {
                let mut o = json!({
                    "executionArn": x.info.id, "stateMachineArn": run.state_machine,
                    "name": x.info.name, "status": status_name(x.status),
                    "startDate": seconds(x.info.start_ms), "mapRunArn": run.arn,
                    "itemCount": x.info.meta["itemCount"], "redriveCount": 0,
                });
                if let Some(stop) = x.stop_ms {
                    o["stopDate"] = seconds(stop);
                }
                o
            })
            .collect();
        page(items, body, "executions")
    }
}
