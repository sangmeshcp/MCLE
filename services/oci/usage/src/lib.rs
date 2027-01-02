#![forbid(unsafe_code)]
//! OCI Budgets: budgets and their alert rules. Nothing is metered.

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_oci::ocid::{invalid, not_found, Kind, Ocids};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Map, Value};
use std::sync::{Arc, Mutex, PoisonError};

static BUDGET: Kind = Kind::new("Budget", "Budgets", "budgetId", "budget", "ACTIVE");
static RULE: Kind = Kind::new(
    "AlertRule",
    "AlertRules",
    "alertRuleId",
    "alertrule",
    "ACTIVE",
);

const RULE_FIELDS: [&str; 9] = [
    "displayName",
    "description",
    "type",
    "threshold",
    "thresholdType",
    "recipients",
    "message",
    "freeformTags",
    "definedTags",
];
const BUDGET_FIELDS: [&str; 10] = [
    "displayName",
    "description",
    "amount",
    "resetPeriod",
    "processingPeriodType",
    "budgetProcessingPeriodStartOffset",
    "startDate",
    "endDate",
    "freeformTags",
    "definedTags",
];

/// Makes a check and the write it allows one step.
static WRITES: Mutex<()> = Mutex::new(());

struct Budgets {
    ocids: Ocids,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Budgets {
        ocids: Ocids::new(host),
    })
}

/// The members of `body`, refusing any outside `known`.
fn only(body: &Value, known: &[&str]) -> Result<Map<String, Value>, CloudError> {
    let mut out = body.as_object().cloned().unwrap_or_default();
    out.retain(|_, v| !v.is_null());
    match out.keys().find(|k| !known.contains(&k.as_str())) {
        Some(k) => Err(invalid(format!("{k} cannot be set here"))),
        None => Ok(out),
    }
}

fn one_of(body: &Value, key: &str, allowed: &[&str]) -> Result<(), CloudError> {
    match body[key].as_str() {
        Some(v) if allowed.contains(&v) => Ok(()),
        _ => Err(invalid(format!(
            "{key} must be one of {}",
            allowed.join(", ")
        ))),
    }
}

fn positive(body: &Value, key: &str) -> Result<(), CloudError> {
    match body[key].as_f64().is_some_and(|v| v > 0.0) {
        true => Ok(()),
        false => Err(invalid(format!("{key} must be a positive number"))),
    }
}

/// Checks a budget about to be stored.
fn check_budget(b: &Value) -> Result<(), CloudError> {
    positive(b, "amount")?;
    one_of(b, "resetPeriod", &["MONTHLY"])?;
    one_of(
        b,
        "processingPeriodType",
        &["INVOICE", "MONTH", "SINGLE_USE"],
    )?;
    let offset = &b["budgetProcessingPeriodStartOffset"];
    if !offset.is_null() && !offset.as_i64().is_some_and(|d| (1..=31).contains(&d)) {
        return Err(invalid(
            "budgetProcessingPeriodStartOffset must be from 1 to 31",
        ));
    }
    let single = b["processingPeriodType"] == "SINGLE_USE";
    if ["startDate", "endDate"]
        .iter()
        .any(|k| b[*k].is_string() != single)
    {
        return Err(invalid(
            "startDate and endDate are given for a SINGLE_USE budget, and only for one",
        ));
    }
    Ok(())
}

fn check_rule(r: &Value) -> Result<(), CloudError> {
    one_of(r, "type", &["ACTUAL", "FORECAST"])?;
    one_of(r, "thresholdType", &["PERCENTAGE", "ABSOLUTE"])?;
    positive(r, "threshold")
}

impl Budgets {
    fn create_budget(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let mut known = BUDGET_FIELDS.to_vec();
        known.extend([
            "compartmentId",
            "targetType",
            "targets",
            "targetCompartmentId",
        ]);
        let mut b = only(body, &known)?;
        let compartment = b
            .get("compartmentId")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if !compartment.starts_with("ocid1.tenancy.") {
            return Err(invalid(
                "Budgets are created in the root compartment: compartmentId must be the tenancy",
            ));
        }
        b.entry("targetType").or_insert(json!("COMPARTMENT"));
        // The older single-target field stands for a list of one.
        if let Some(old) = b.remove("targetCompartmentId") {
            b.entry("targets").or_insert(json!([old]));
        }
        let targets = b.get("targets").and_then(Value::as_array);
        if !targets.is_some_and(|t| t.len() == 1 && t[0].as_str().is_some_and(|s| !s.is_empty())) {
            return Err(invalid("targets must name exactly one target"));
        }
        b.entry("processingPeriodType").or_insert(json!("MONTH"));
        let mut b = Value::Object(b);
        one_of(&b, "targetType", &["COMPARTMENT", "TAG"])?;
        check_budget(&b)?;
        if b["targetType"] == "COMPARTMENT" {
            b["targetCompartmentId"] = b["targets"][0].clone();
        }
        if b["displayName"].is_null() {
            b["displayName"] = json!(format!("budget{}", self.ocids.now()));
        }
        b["version"] = json!(1);
        b["timeUpdated"] = json!(self.ocids.now());
        self.ocids
            .create(ctx, &BUDGET, b.as_object().cloned().unwrap_or_default())
    }

    fn rules(&self, ctx: &RequestContext, budget: &str) -> Vec<Value> {
        let mut found = self.ocids.all(ctx, &RULE, None);
        found.retain(|r| r["budgetId"] == budget);
        found
    }

    /// The rule `id` of the budget `budget`.
    fn rule(&self, ctx: &RequestContext, budget: &str, id: &str) -> Result<Value, CloudError> {
        let found = self.ocids.get(ctx, &RULE, id)?;
        match found["budgetId"] == budget {
            true => Ok(found),
            false => Err(not_found(RULE.noun, id)),
        }
    }

    fn view(&self, ctx: &RequestContext, mut budget: Value) -> Value {
        let id = budget["id"].as_str().unwrap_or_default().to_string();
        budget["alertRuleCount"] = json!(self.rules(ctx, &id).len());
        budget
    }

    fn create_rule(
        &self,
        ctx: &RequestContext,
        budget: &str,
        body: &Value,
    ) -> Result<Value, CloudError> {
        let held = self.ocids.get(ctx, &BUDGET, budget)?;
        let mut r = Value::Object(only(body, &RULE_FIELDS)?);
        check_rule(&r)?;
        if r["displayName"].is_null() {
            r["displayName"] = json!(format!("alertrule{}", self.ocids.now()));
        }
        r["budgetId"] = json!(budget);
        r["compartmentId"] = held["compartmentId"].clone();
        r["version"] = json!(1);
        r["timeUpdated"] = json!(self.ocids.now());
        self.ocids
            .create(ctx, &RULE, r.as_object().cloned().unwrap_or_default())
    }

    /// Replaces the given members of a budget or rule after checking the result.
    fn update(
        &self,
        ctx: &RequestContext,
        kind: &Kind,
        held: Value,
        body: &Value,
        known: &[&str],
        check: fn(&Value) -> Result<(), CloudError>,
    ) -> Result<Value, CloudError> {
        let patch = only(body, known)?;
        let mut next = held.clone();
        for (k, v) in &patch {
            next[k] = v.clone();
        }
        check(&next)?;
        let mut patch = Value::Object(patch);
        patch["version"] = json!(held["version"].as_i64().unwrap_or(0) + 1);
        patch["timeUpdated"] = json!(self.ocids.now());
        self.ocids
            .update(ctx, kind, held["id"].as_str().unwrap_or_default(), &patch)
    }
}

/// A page of `found`, filtered by the name and state asked for.
fn listed(mut found: Vec<Value>, input: &OpInput) -> Result<OpOutput, CloudError> {
    for key in ["displayName", "lifecycleState"] {
        if let Some(want) = input.query(key) {
            found.retain(|v| v[key] == want);
        }
    }
    if input.query("sortOrder") == Some("DESC") {
        found.reverse();
    }
    let number = |name: &str| match input.query(name) {
        Some(v) => v
            .parse::<usize>()
            .map(Some)
            .map_err(|_| invalid(format!("{name} must be a number"))),
        None => Ok(None),
    };
    let start = number("page")?.unwrap_or(0).min(found.len());
    let limit = number("limit")?.filter(|n| *n > 0).unwrap_or(100);
    let end = start.saturating_add(limit).min(found.len());
    let out = OpOutput::json(Value::Array(found[start..end].to_vec()));
    Ok(match end < found.len() {
        true => out.with_header("opc-next-page", end.to_string()),
        false => out,
    })
}

#[async_trait::async_trait]
impl ServiceFacade for Budgets {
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
        let _guard = WRITES.lock().unwrap_or_else(PoisonError::into_inner);
        let body = &input.body;
        let budget = input.param(BUDGET.param).unwrap_or_default();
        let rule = input.param(RULE.param).unwrap_or_default();
        let json = |v: Value| Ok(OpOutput::json(v));
        match meta.name {
            "CreateBudget" => json(self.view(ctx, self.create_budget(ctx, body)?)),
            "GetBudget" => json(self.view(ctx, self.ocids.get(ctx, &BUDGET, budget)?)),
            "UpdateBudget" => {
                let held = self.ocids.get(ctx, &BUDGET, budget)?;
                let next = self.update(ctx, &BUDGET, held, body, &BUDGET_FIELDS, check_budget)?;
                json(self.view(ctx, next))
            }
            "DeleteBudget" => {
                self.ocids.get(ctx, &BUDGET, budget)?;
                for r in self.rules(ctx, budget) {
                    self.ocids
                        .delete(ctx, &RULE, r["id"].as_str().unwrap_or_default())?;
                }
                self.ocids.delete(ctx, &BUDGET, budget)?;
                Ok(OpOutput::empty(204))
            }
            "ListBudgets" => {
                let compartment = input
                    .query("compartmentId")
                    .ok_or_else(|| invalid("compartmentId is required"))?;
                let kind = input.query("targetType").filter(|t| *t != "ALL");
                let found = self
                    .ocids
                    .all(ctx, &BUDGET, Some(compartment))
                    .into_iter()
                    .filter(|b| kind.is_none_or(|k| b["targetType"] == k))
                    .map(|b| self.view(ctx, b))
                    .collect();
                listed(found, &input)
            }
            "CreateAlertRule" => json(self.create_rule(ctx, budget, body)?),
            "GetAlertRule" => json(self.rule(ctx, budget, rule)?),
            "UpdateAlertRule" => {
                let held = self.rule(ctx, budget, rule)?;
                json(self.update(ctx, &RULE, held, body, &RULE_FIELDS, check_rule)?)
            }
            "DeleteAlertRule" => {
                self.rule(ctx, budget, rule)?;
                self.ocids.delete(ctx, &RULE, rule)?;
                Ok(OpOutput::empty(204))
            }
            "ListAlertRules" => {
                self.ocids.get(ctx, &BUDGET, budget)?;
                listed(self.rules(ctx, budget), &input)
            }
            name => Err(CloudError::not_implemented("usage", name)),
        }
    }
}
