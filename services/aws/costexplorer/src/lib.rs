#![forbid(unsafe_code)]

//! Cost Explorer: cost category definitions and anomaly monitors and subscriptions. No usage
//! is metered and nothing has a price, so reports of cost and usage are refused.

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    Scope, ServiceFacade, ServiceManifest, Store,
};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use time::format_description::well_known::Rfc3339;

const MATCHES: [&str; 6] = ["Or", "And", "Not", "Dimensions", "Tags", "CostCategories"];

pub struct CostExplorer {
    host: Host,
    /// `category`, `monitor` and `subscription` records: `{"record": …, "tags": […]}`.
    records: Store<Value>,
    lock: Mutex<()>,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(CostExplorer {
        host: host.clone(),
        records: Store::new(host.state.clone(), "costexplorer"),
        lock: Mutex::new(()),
    })
}

fn fail(code: &str, message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code(code)
}

fn invalid(message: impl Into<String>) -> CloudError {
    fail("ValidationException", message)
}

#[derive(Clone, Copy)]
enum Kind {
    Category,
    Monitor,
    Subscription,
}

impl Kind {
    fn path(self) -> &'static str {
        match self {
            Kind::Category => "costcategory",
            Kind::Monitor => "anomalymonitor",
            Kind::Subscription => "anomalysubscription",
        }
    }

    fn arn_member(self) -> &'static str {
        match self {
            Kind::Category => "CostCategoryArn",
            Kind::Monitor => "MonitorArn",
            Kind::Subscription => "SubscriptionArn",
        }
    }

    fn unknown(self, arn: &str) -> CloudError {
        let code = match self {
            Kind::Category => "ResourceNotFoundException",
            Kind::Monitor => "UnknownMonitorException",
            Kind::Subscription => "UnknownSubscriptionException",
        };
        fail(code, format!("{arn} does not exist"))
    }
}

/// A rule's expression, which is exactly one match or combination of them.
fn check_expression(e: &Value, depth: u8) -> Result<(), CloudError> {
    let members: Vec<&str> = e
        .as_object()
        .map(|o| o.keys().map(String::as_str).collect())
        .unwrap_or_default();
    let [member] = members[..] else {
        return Err(invalid("an expression holds exactly one member"));
    };
    if !MATCHES.contains(&member) || depth > 10 {
        return Err(invalid(format!(
            "MCLE does not accept the expression {member}"
        )));
    }
    match member {
        "Not" => check_expression(&e["Not"], depth + 1),
        "Or" | "And" => {
            let list = e[member]
                .as_array()
                .filter(|l| !l.is_empty())
                .ok_or_else(|| invalid(format!("{member} is empty")))?;
            list.iter().try_for_each(|e| check_expression(e, depth + 1))
        }
        _ => Ok(()),
    }
}

fn check_category(record: &Value) -> Result<(), CloudError> {
    if !record["Name"]
        .as_str()
        .is_some_and(|n| !n.is_empty() && n.len() <= 50)
    {
        return Err(invalid("Name is up to 50 characters"));
    }
    if record["RuleVersion"] != "CostCategoryExpression.v1" {
        return Err(invalid("RuleVersion is CostCategoryExpression.v1"));
    }
    let rules = record["Rules"]
        .as_array()
        .filter(|r| (1..=500).contains(&r.len()))
        .ok_or_else(|| invalid("Rules holds from 1 to 500 rules"))?;
    for rule in rules {
        if rule["Type"] == "INHERITED_VALUE" {
            if rule["InheritedValue"]["DimensionName"].as_str().is_none() {
                return Err(invalid("an inherited value names a dimension"));
            }
        } else {
            if rule["Value"].as_str().is_none_or(str::is_empty) {
                return Err(invalid("a regular rule has a Value"));
            }
            check_expression(&rule["Rule"], 0)?;
        }
    }
    Ok(())
}

fn check_tags(add: &Value, tags: &mut Vec<Value>) -> Result<(), CloudError> {
    for t in add.as_array().into_iter().flatten() {
        let key = t["Key"].as_str().unwrap_or_default();
        if key.is_empty() || key.starts_with("aws:") {
            return Err(invalid("Invalid tag key"));
        }
        tags.retain(|have| have["Key"] != key);
        tags.push(t.clone());
    }
    if tags.len() > 200 {
        return Err(fail("TooManyTagsException", "at most 200 tags"));
    }
    Ok(())
}

/// A page of `items`, by `NextToken` or `NextPageToken`.
fn page(body: &Value, items: Vec<Value>, member: &str, token: &str) -> Result<Value, CloudError> {
    let from = match body[token].as_str() {
        None => 0,
        Some(t) => t
            .parse::<usize>()
            .ok()
            .filter(|n| *n <= items.len())
            .ok_or_else(|| fail("InvalidNextTokenException", "Invalid token"))?,
    };
    let size = body["MaxResults"]
        .as_u64()
        .map_or(100, |n| (n as usize).clamp(1, 100));
    let total = items.len();
    let mut out = json!({});
    out[member] = items.into_iter().skip(from).take(size).collect();
    if from + size < total {
        out[token] = json!((from + size).to_string());
    }
    Ok(out)
}

struct At<'a> {
    ctx: &'a RequestContext,
    account: String,
}

impl CostExplorer {
    fn all(&self, at: &At, kind: Kind) -> Vec<Value> {
        self.records
            .list(&at.ctx.sandbox, &format!("{}/{}/", at.account, kind.path()))
            .into_iter()
            .map(|(_, v)| v)
            .collect()
    }

    /// The key of the record `arn` names.
    fn key(&self, at: &At, arn: &str) -> String {
        let rest = arn.rsplit_once(':').map_or("", |(_, r)| r);
        format!("{}/{rest}", at.account)
    }

    fn get(&self, at: &At, kind: Kind, arn: &str) -> Result<Value, CloudError> {
        self.records
            .get(&at.ctx.sandbox, &self.key(at, arn))
            .filter(|r| r["record"][kind.arn_member()] == arn)
            .ok_or_else(|| kind.unknown(arn))
    }

    fn save(&self, at: &At, kind: Kind, entry: &Value) -> Result<(), CloudError> {
        let arn = entry["record"][kind.arn_member()]
            .as_str()
            .unwrap_or_default();
        self.records
            .put(&at.ctx.sandbox, &self.key(at, arn), entry)?;
        Ok(())
    }

    fn create(
        &self,
        at: &At,
        kind: Kind,
        mut record: Value,
        tags: &Value,
    ) -> Result<String, CloudError> {
        let arn = format!(
            "arn:aws:ce::{}:{}/{}",
            at.account,
            kind.path(),
            self.host.ids.uuid()
        );
        record[kind.arn_member()] = json!(arn);
        let mut kept = Vec::new();
        check_tags(tags, &mut kept)?;
        self.save(at, kind, &json!({ "record": record, "tags": kept }))?;
        Ok(arn)
    }

    fn check_subscription(&self, at: &At, s: &Value) -> Result<(), CloudError> {
        if s["SubscriptionName"].as_str().is_none_or(str::is_empty) {
            return Err(invalid("SubscriptionName is required"));
        }
        let monitors = s["MonitorArnList"]
            .as_array()
            .filter(|m| !m.is_empty())
            .ok_or_else(|| invalid("MonitorArnList is required"))?;
        for arn in monitors {
            self.get(at, Kind::Monitor, arn.as_str().unwrap_or_default())?;
        }
        // An immediate alert goes to SNS; a summary goes by email.
        let wanted = match s["Frequency"].as_str() {
            Some("IMMEDIATE") => "SNS",
            Some("DAILY" | "WEEKLY") => "EMAIL",
            _ => return Err(invalid("Frequency is DAILY, IMMEDIATE or WEEKLY")),
        };
        let subscribers = s["Subscribers"]
            .as_array()
            .filter(|l| !l.is_empty())
            .ok_or_else(|| invalid("Subscribers is required"))?;
        for one in subscribers {
            let address = one["Address"].as_str().unwrap_or_default();
            let fits = match wanted {
                "SNS" => address.starts_with("arn:aws:sns:"),
                _ => address.contains('@'),
            };
            if one["Type"] != wanted || !fits {
                return Err(invalid(format!(
                    "a {} subscription takes {wanted} subscribers",
                    s["Frequency"].as_str().unwrap_or_default()
                )));
            }
        }
        if s["Threshold"].is_null() && s["ThresholdExpression"].is_null() {
            return Err(invalid("Threshold or ThresholdExpression is required"));
        }
        Ok(())
    }

    fn run(&self, at: &At, op: &str, body: &Value) -> Result<Value, CloudError> {
        let now = self.host.clock.now();
        let today = now.date();
        let stamp = now.format(&Rfc3339).unwrap_or_default();
        let month = format!(
            "{}-{:02}-01T00:00:00Z",
            today.year(),
            u8::from(today.month())
        );
        let arn_of = |kind: Kind| body[kind.arn_member()].as_str().unwrap_or_default();
        let effective = |body: &Value| match body["EffectiveStart"].as_str() {
            None => Ok(month.clone()),
            Some(s) if s.len() == 20 && s.ends_with("-01T00:00:00Z") && *s <= *month => {
                Ok(s.to_string())
            }
            Some(_) => Err(invalid(
                "EffectiveStart is the first day of this month or of an earlier one",
            )),
        };
        Ok(match op {
            "CreateCostCategoryDefinition" | "UpdateCostCategoryDefinition" => {
                let mut entry = match op.starts_with("Update") {
                    true => self.get(at, Kind::Category, arn_of(Kind::Category))?,
                    false => json!({ "record": { "Name": body["Name"] } }),
                };
                let record = &mut entry["record"];
                for member in ["RuleVersion", "Rules", "SplitChargeRules", "DefaultValue"] {
                    record[member] = body[member].clone();
                }
                record["EffectiveStart"] = json!(effective(body)?);
                record["ProcessingStatus"] =
                    json!([{ "Component": "COST_EXPLORER", "Status": "APPLIED" }]);
                if let Some(o) = record.as_object_mut() {
                    o.retain(|_, v| !v.is_null());
                }
                check_category(record)?;
                let start = record["EffectiveStart"].clone();
                let arn = if op.starts_with("Update") {
                    self.save(at, Kind::Category, &entry)?;
                    entry["record"]["CostCategoryArn"].clone()
                } else {
                    if self
                        .all(at, Kind::Category)
                        .iter()
                        .any(|c| c["record"]["Name"] == body["Name"])
                    {
                        return Err(invalid("a cost category of that name exists"));
                    }
                    let record = entry["record"].take();
                    json!(self.create(at, Kind::Category, record, &body["ResourceTags"])?)
                };
                json!({ "CostCategoryArn": arn, "EffectiveStart": start })
            }
            "DescribeCostCategoryDefinition" => {
                let entry = self.get(at, Kind::Category, arn_of(Kind::Category))?;
                json!({ "CostCategory": entry["record"] })
            }
            "DeleteCostCategoryDefinition" => {
                let arn = arn_of(Kind::Category);
                self.get(at, Kind::Category, arn)?;
                self.records.delete(&at.ctx.sandbox, &self.key(at, arn));
                json!({ "CostCategoryArn": arn, "EffectiveEnd": month })
            }
            "ListCostCategoryDefinitions" => {
                let items = self
                    .all(at, Kind::Category)
                    .into_iter()
                    .map(|c| {
                        let r = &c["record"];
                        let rules = r["Rules"].as_array().cloned().unwrap_or_default();
                        let mut values: Vec<&str> =
                            rules.iter().filter_map(|r| r["Value"].as_str()).collect();
                        values.sort_unstable();
                        values.dedup();
                        json!({
                            "CostCategoryArn": r["CostCategoryArn"],
                            "Name": r["Name"],
                            "EffectiveStart": r["EffectiveStart"],
                            "NumberOfRules": rules.len(),
                            "ProcessingStatus": r["ProcessingStatus"],
                            "Values": values,
                            "DefaultValue": r["DefaultValue"],
                        })
                    })
                    .collect();
                page(body, items, "CostCategoryReferences", "NextToken")?
            }
            "CreateAnomalyMonitor" => {
                let mut record = body["AnomalyMonitor"].clone();
                if record["MonitorName"].as_str().is_none_or(str::is_empty) {
                    return Err(invalid("MonitorName is required"));
                }
                match record["MonitorType"].as_str() {
                    Some("DIMENSIONAL") => {
                        let dimension = record["MonitorDimension"].as_str().unwrap_or_default();
                        if !["SERVICE", "LINKED_ACCOUNT", "TAG", "COST_CATEGORY"]
                            .contains(&dimension)
                        {
                            return Err(invalid("Invalid MonitorDimension"));
                        }
                        if self
                            .all(at, Kind::Monitor)
                            .iter()
                            .any(|m| m["record"]["MonitorDimension"] == dimension)
                        {
                            return Err(fail(
                                "LimitExceededException",
                                "a monitor of that dimension exists",
                            ));
                        }
                    }
                    Some("CUSTOM") => check_expression(&record["MonitorSpecification"], 0)?,
                    _ => return Err(invalid("MonitorType is DIMENSIONAL or CUSTOM")),
                }
                record["CreationDate"] = json!(stamp);
                record["LastUpdatedDate"] = json!(stamp);
                let arn = self.create(at, Kind::Monitor, record, &body["ResourceTags"])?;
                json!({ "MonitorArn": arn })
            }
            "UpdateAnomalyMonitor" => {
                let arn = arn_of(Kind::Monitor);
                let mut entry = self.get(at, Kind::Monitor, arn)?;
                if let Some(name) = body["MonitorName"].as_str().filter(|n| !n.is_empty()) {
                    entry["record"]["MonitorName"] = json!(name);
                }
                entry["record"]["LastUpdatedDate"] = json!(stamp);
                self.save(at, Kind::Monitor, &entry)?;
                json!({ "MonitorArn": arn })
            }
            "CreateAnomalySubscription" => {
                let mut record = body["AnomalySubscription"].clone();
                self.check_subscription(at, &record)?;
                record["AccountId"] = json!(at.account);
                let arn = self.create(at, Kind::Subscription, record, &body["ResourceTags"])?;
                json!({ "SubscriptionArn": arn })
            }
            "UpdateAnomalySubscription" => {
                let arn = arn_of(Kind::Subscription);
                let mut entry = self.get(at, Kind::Subscription, arn)?;
                for member in [
                    "Threshold",
                    "Frequency",
                    "MonitorArnList",
                    "Subscribers",
                    "SubscriptionName",
                    "ThresholdExpression",
                ] {
                    if !body[member].is_null() {
                        entry["record"][member] = body[member].clone();
                    }
                }
                self.check_subscription(at, &entry["record"])?;
                self.save(at, Kind::Subscription, &entry)?;
                json!({ "SubscriptionArn": arn })
            }
            "DeleteAnomalyMonitor" | "DeleteAnomalySubscription" => {
                let kind = match op {
                    "DeleteAnomalyMonitor" => Kind::Monitor,
                    _ => Kind::Subscription,
                };
                let arn = arn_of(kind);
                self.get(at, kind, arn)?;
                self.records.delete(&at.ctx.sandbox, &self.key(at, arn));
                json!({})
            }
            "GetAnomalyMonitors" | "GetAnomalySubscriptions" => {
                let (kind, list, member) = match op {
                    "GetAnomalyMonitors" => (Kind::Monitor, "MonitorArnList", "AnomalyMonitors"),
                    _ => (
                        Kind::Subscription,
                        "SubscriptionArnList",
                        "AnomalySubscriptions",
                    ),
                };
                let mut items = Vec::new();
                match body[list].as_array().filter(|l| !l.is_empty()) {
                    Some(arns) => {
                        for arn in arns {
                            let entry = self.get(at, kind, arn.as_str().unwrap_or_default())?;
                            items.push(entry["record"].clone());
                        }
                    }
                    None => {
                        items.extend(self.all(at, kind).into_iter().map(|e| e["record"].clone()))
                    }
                }
                if let Some(monitor) = body["MonitorArn"].as_str() {
                    items.retain(|s| {
                        s["MonitorArnList"]
                            .as_array()
                            .is_some_and(|l| l.iter().any(|a| a == monitor))
                    });
                }
                page(body, items, member, "NextPageToken")?
            }
            // No cost is ever incurred, so there is no anomaly to report.
            "GetAnomalies" => {
                if let Some(arn) = body["MonitorArn"].as_str() {
                    self.get(at, Kind::Monitor, arn)?;
                }
                json!({ "Anomalies": [] })
            }
            "TagResource" | "UntagResource" | "ListTagsForResource" => {
                let arn = body["ResourceArn"].as_str().unwrap_or_default();
                let kind = [Kind::Category, Kind::Monitor, Kind::Subscription]
                    .into_iter()
                    .find(|k| arn.contains(&format!(":{}/", k.path())))
                    .ok_or_else(|| fail("ResourceNotFoundException", "no such resource"))?;
                let mut entry = self.get(at, kind, arn).map_err(|_| {
                    fail("ResourceNotFoundException", format!("{arn} does not exist"))
                })?;
                let mut tags = entry["tags"].as_array().cloned().unwrap_or_default();
                match op {
                    "ListTagsForResource" => return Ok(json!({ "ResourceTags": tags })),
                    "TagResource" => check_tags(&body["ResourceTags"], &mut tags)?,
                    _ => {
                        let keys = body["ResourceTagKeys"]
                            .as_array()
                            .ok_or_else(|| invalid("ResourceTagKeys is required"))?;
                        tags.retain(|t| !keys.contains(&t["Key"]));
                    }
                }
                entry["tags"] = json!(tags);
                self.save(at, kind, &entry)?;
                json!({})
            }
            "GetCostAndUsage"
            | "GetCostAndUsageWithResources"
            | "GetCostForecast"
            | "GetUsageForecast"
            | "GetDimensionValues"
            | "GetTags" => {
                return Err(fail(
                    "DataUnavailableException",
                    "MCLE meters no usage and has no prices, so it has no cost data",
                ))
            }
            _ => return Err(CloudError::not_implemented(&at.ctx.service, &at.ctx.op)),
        })
    }
}

#[async_trait::async_trait]
impl ServiceFacade for CostExplorer {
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
        let account = match &ctx.scope {
            Scope::Aws { account, .. } => account.clone(),
            _ => "000000000000".into(),
        };
        let at = At { ctx, account };
        let _held = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        self.run(&at, meta.name, &input.body).map(OpOutput::json)
    }
}
