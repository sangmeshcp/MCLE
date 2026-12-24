#![forbid(unsafe_code)]

//! EventBridge Scheduler. Schedules live in the state store; `dispatch.rs` fires them on the
//! MCLE clock and delivers to their targets as their execution roles.

#[path = "../gen/mod.rs"]
pub mod gen;

mod dispatch;
mod target;

use dispatch::{Dispatcher, Pending};
use mcle_engine_schedule::{parse, Expression};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    SandboxId, Scope, ServiceFacade, ServiceManifest, Store,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};
use time::OffsetDateTime;

/// Schedules per account and region, to bound what one sandbox can keep firing.
const MAX_SCHEDULES: usize = 10_000;
const MAX_GROUPS: usize = 500;

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Group {
    arn: String,
    name: String,
    created_ms: i64,
    tags: BTreeMap<String, String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Schedule {
    arn: String,
    name: String,
    group: String,
    expression: String,
    timezone: String,
    start_ms: Option<i64>,
    end_ms: Option<i64>,
    description: Option<String>,
    state: String,
    window: Value,
    target: Value,
    after_completion: String,
    created_ms: i64,
    modified_ms: i64,
    client_token: Option<String>,
    /// The next occurrence, if there is one.
    next_ms: Option<i64>,
    /// Raised by an update; deliveries made for an older one are dropped.
    version: u64,
}

pub struct Scheduler {
    pub(crate) host: Host,
    pub(crate) groups: Store<Group>,
    pub(crate) schedules: Store<Schedule>,
    pub(crate) pending: Store<Pending>,
    /// Serializes changes to schedules and deliveries.
    lock: Mutex<()>,
    pub(crate) dispatcher: Dispatcher,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Service(Arc::new(Scheduler {
        host: host.clone(),
        groups: Store::new(host.state.clone(), "scheduler-groups"),
        schedules: Store::new(host.state.clone(), "scheduler-schedules"),
        pending: Store::new(host.state.clone(), "scheduler-pending"),
        lock: Mutex::new(()),
        dispatcher: Dispatcher::default(),
    })))
}

struct Service(Arc<Scheduler>);

#[async_trait::async_trait]
impl ServiceFacade for Service {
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
        self.0.restart(sandboxes);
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
        let s = &self.0;
        let out = match meta.name {
            "CreateSchedule" => s.put_schedule(ctx, &input, true).await,
            "UpdateSchedule" => s.put_schedule(ctx, &input, false).await,
            "GetSchedule" => s.get_schedule(ctx, &input),
            "DeleteSchedule" => s.delete_schedule(ctx, &input),
            "ListSchedules" => s.list_schedules(ctx, &input),
            "CreateScheduleGroup" => s.create_group(ctx, &input),
            "GetScheduleGroup" => s.get_group(ctx, &input),
            "DeleteScheduleGroup" => s.delete_group(ctx, &input),
            "ListScheduleGroups" => s.list_groups(ctx, &input),
            "TagResource" => s.tag(ctx, &input),
            "UntagResource" => s.untag(ctx, &input),
            "ListTagsForResource" => s.list_tags(ctx, &input),
            name => Err(CloudError::not_implemented("scheduler", name)),
        }?;
        s.watch(&ctx.sandbox);
        Ok(OpOutput::json(out))
    }
}

pub(crate) fn invalid(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("ValidationException")
}

fn missing(what: &str, name: &str) -> CloudError {
    CloudError::not_found(format!("{what} {name} does not exist."))
        .with_code("ResourceNotFoundException")
}

fn conflict(what: &str) -> CloudError {
    CloudError::conflict(what).with_code("ConflictException")
}

pub(crate) fn millis(t: OffsetDateTime) -> i64 {
    (t.unix_timestamp_nanos() / 1_000_000) as i64
}

pub(crate) fn at_millis(ms: i64) -> OffsetDateTime {
    OffsetDateTime::from_unix_timestamp_nanos(i128::from(ms) * 1_000_000)
        .unwrap_or(OffsetDateTime::UNIX_EPOCH)
}

fn seconds(ms: i64) -> f64 {
    ms as f64 / 1000.0
}

fn location(ctx: &RequestContext) -> (String, String) {
    match &ctx.scope {
        Scope::Aws { account, region } => (account.clone(), region.clone()),
        _ => ("000000000000".into(), "us-east-1".into()),
    }
}

fn valid_name(name: &str) -> Result<(), CloudError> {
    let ok = (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c));
    ok.then_some(()).ok_or_else(|| {
        invalid(format!(
            "Value '{name}' at 'name' must be 1 to 64 letters, digits, '-', '_' or '.'"
        ))
    })
}

/// A page of `items`, which are sorted by their key; the token is the last key returned.
fn page<T>(
    input: &OpInput,
    items: Vec<(String, T)>,
) -> Result<(Vec<T>, Option<String>), CloudError> {
    let size = match input.query("MaxResults") {
        None => 100,
        Some(v) => v
            .parse::<usize>()
            .ok()
            .filter(|n| (1..=100).contains(n))
            .ok_or_else(|| invalid("MaxResults must be between 1 and 100"))?,
    };
    let after = input.query("NextToken").unwrap_or_default();
    let mut rest = items.into_iter().filter(|(k, _)| k.as_str() > after);
    let mut out = Vec::new();
    let mut last = None;
    for (k, v) in rest.by_ref().take(size) {
        last = Some(k);
        out.push(v);
    }
    let next = rest.next().and(last);
    Ok((out, next))
}

fn listing(member: &str, values: Vec<Value>, next: Option<String>) -> Value {
    let mut out = json!({ member: values });
    if let Some(n) = next {
        out["NextToken"] = json!(n);
    }
    out
}

fn tags_of(v: &Value) -> Result<BTreeMap<String, String>, CloudError> {
    let mut out = BTreeMap::new();
    for t in v.as_array().into_iter().flatten() {
        match (t["Key"].as_str(), t["Value"].as_str()) {
            (Some(k), Some(v)) if (1..=128).contains(&k.len()) && v.len() <= 256 => {
                out.insert(k.to_string(), v.to_string());
            }
            _ => return Err(invalid("a tag needs a Key and a Value")),
        }
    }
    if out.len() > 50 {
        return Err(invalid("a resource can have at most 50 tags"));
    }
    Ok(out)
}

impl Scheduler {
    pub(crate) fn lock(&self) -> MutexGuard<'_, ()> {
        self.lock.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn group_key(ctx: &RequestContext, group: &str) -> String {
        let (account, region) = location(ctx);
        format!("{account}/{region}/{group}")
    }

    fn group_arn(ctx: &RequestContext, group: &str) -> String {
        let (account, region) = location(ctx);
        format!("arn:aws:scheduler:{region}:{account}:schedule-group/{group}")
    }

    /// The group, `default` existing in every account and region.
    fn group(&self, ctx: &RequestContext, name: &str) -> Result<Group, CloudError> {
        match self.groups.get(&ctx.sandbox, &Self::group_key(ctx, name)) {
            Some(g) => Ok(g),
            None if name == "default" => Ok(Group {
                arn: Self::group_arn(ctx, name),
                name: name.into(),
                created_ms: 0,
                tags: BTreeMap::new(),
            }),
            None => Err(missing("Schedule group", name)),
        }
    }

    fn create_group(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        let name = input.param("Name").unwrap_or_default();
        valid_name(name)?;
        let _guard = self.lock();
        let key = Self::group_key(ctx, name);
        if name == "default" || self.groups.get(&ctx.sandbox, &key).is_some() {
            return Err(conflict("Schedule group already exists."));
        }
        if self.groups.list(&ctx.sandbox, "").len() >= MAX_GROUPS {
            return Err(CloudError::invalid("too many schedule groups")
                .with_code("ServiceQuotaExceededException"));
        }
        let group = Group {
            arn: Self::group_arn(ctx, name),
            name: name.into(),
            created_ms: millis(self.host.clock.now()),
            tags: tags_of(&input.body["Tags"])?,
        };
        self.groups.put(&ctx.sandbox, &key, &group)?;
        Ok(json!({ "ScheduleGroupArn": group.arn }))
    }

    fn group_view(g: &Group) -> Value {
        json!({
            "Arn": g.arn, "Name": g.name, "State": "ACTIVE",
            "CreationDate": seconds(g.created_ms), "LastModificationDate": seconds(g.created_ms),
        })
    }

    fn get_group(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        self.group(ctx, input.param("Name").unwrap_or_default())
            .map(|g| Self::group_view(&g))
    }

    fn delete_group(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        let name = input.param("Name").unwrap_or_default();
        if name == "default" {
            return Err(invalid("Cannot delete the default schedule group"));
        }
        let _guard = self.lock();
        let key = Self::group_key(ctx, name);
        self.groups
            .delete(&ctx.sandbox, &key)
            .ok_or_else(|| missing("Schedule group", name))?;
        for (k, _) in self.schedules.list(&ctx.sandbox, &format!("{key}/")) {
            self.schedules.delete(&ctx.sandbox, &k);
        }
        Ok(json!({}))
    }

    fn list_groups(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        let prefix = input.query("NamePrefix").unwrap_or_default();
        let (account, region) = location(ctx);
        let mut all: BTreeMap<String, Group> = self
            .groups
            .list(&ctx.sandbox, &format!("{account}/{region}/"))
            .into_iter()
            .map(|(_, g)| (g.name.clone(), g))
            .collect();
        all.insert("default".into(), self.group(ctx, "default")?);
        let items = all
            .into_iter()
            .filter(|(n, _)| n.starts_with(prefix))
            .collect();
        let (items, next) = page(input, items)?;
        let views = items.iter().map(Self::group_view).collect();
        Ok(listing("ScheduleGroups", views, next))
    }

    fn tagged(&self, ctx: &RequestContext, input: &OpInput) -> Result<(String, Group), CloudError> {
        let arn = input.param("ResourceArn").unwrap_or_default();
        let name = arn
            .split_once(":schedule-group/")
            .map(|(_, n)| n)
            .ok_or_else(|| invalid("only schedule groups can be tagged"))?;
        let group = self.group(ctx, name)?;
        if group.arn != arn {
            return Err(missing("Resource", arn));
        }
        Ok((Self::group_key(ctx, name), group))
    }

    fn tag(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let (key, mut group) = self.tagged(ctx, input)?;
        group.tags.extend(tags_of(&input.body["Tags"])?);
        if group.tags.len() > 50 {
            return Err(invalid("a resource can have at most 50 tags"));
        }
        self.groups.put(&ctx.sandbox, &key, &group)?;
        Ok(json!({}))
    }

    fn untag(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let (key, mut group) = self.tagged(ctx, input)?;
        for (k, v) in &input.query {
            if k == "TagKeys" {
                group.tags.remove(v);
            }
        }
        self.groups.put(&ctx.sandbox, &key, &group)?;
        Ok(json!({}))
    }

    fn list_tags(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        let (_, group) = self.tagged(ctx, input)?;
        let tags: Vec<Value> = group
            .tags
            .iter()
            .map(|(k, v)| json!({"Key": k, "Value": v}))
            .collect();
        Ok(json!({ "Tags": tags }))
    }

    async fn put_schedule(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        create: bool,
    ) -> Result<Value, CloudError> {
        let name = input.param("Name").unwrap_or_default();
        valid_name(name)?;
        let b = &input.body;
        let group = b["GroupName"].as_str().unwrap_or("default");
        self.group(ctx, group)?;
        let mut schedule = self.build(ctx, name, group, b)?;
        let role = schedule.target["RoleArn"].as_str().unwrap_or_default();
        mcle_cloud_aws::targets::pass_role(&self.host, ctx, role, "scheduler.amazonaws.com")
            .await?;

        let _guard = self.lock();
        let key = format!("{}/{name}", Self::group_key(ctx, group));
        let existing = self.schedules.get(&ctx.sandbox, &key);
        match (&existing, create) {
            (Some(old), true) => {
                let repeat =
                    old.client_token.is_some() && old.client_token == schedule.client_token;
                return match repeat {
                    true => Ok(json!({ "ScheduleArn": old.arn })),
                    false => Err(conflict(&format!("Schedule {name} already exists."))),
                };
            }
            (None, false) => return Err(missing("Schedule", name)),
            (None, true) => {
                if self.schedules.list(&ctx.sandbox, "").len() >= MAX_SCHEDULES {
                    return Err(CloudError::invalid("too many schedules")
                        .with_code("ServiceQuotaExceededException"));
                }
            }
            (Some(old), false) => {
                schedule.created_ms = old.created_ms;
                schedule.version = old.version + 1;
            }
        }
        self.schedules.put(&ctx.sandbox, &key, &schedule)?;
        Ok(json!({ "ScheduleArn": schedule.arn }))
    }

    /// The record a Create or Update request describes; every omitted member takes its default.
    fn build(
        &self,
        ctx: &RequestContext,
        name: &str,
        group: &str,
        b: &Value,
    ) -> Result<Schedule, CloudError> {
        let expression = b["ScheduleExpression"]
            .as_str()
            .ok_or_else(|| invalid("ScheduleExpression is required"))?;
        let parsed = parse(expression).map_err(invalid)?;
        let timezone = b["ScheduleExpressionTimezone"].as_str().unwrap_or("UTC");
        if !["UTC", "Etc/UTC"].contains(&timezone) {
            return Err(invalid(format!(
                "MCLE supports only the UTC time zone, not {timezone:?}: it has no time zone database"
            )));
        }
        let date = |k: &str| -> Result<Option<i64>, CloudError> {
            match &b[k] {
                Value::Null => Ok(None),
                v => v
                    .as_f64()
                    .filter(|s| s.is_finite() && *s >= 0.0 && *s < 1e11)
                    .map(|s| Some((s * 1000.0) as i64))
                    .ok_or_else(|| invalid(format!("{k} is not a timestamp"))),
            }
        };
        let (start_ms, end_ms) = (date("StartDate")?, date("EndDate")?);
        if matches!((start_ms, end_ms), (Some(a), Some(z)) if z <= a) {
            return Err(invalid("EndDate must be after StartDate"));
        }
        let window = &b["FlexibleTimeWindow"];
        let minutes = &window["MaximumWindowInMinutes"];
        match window["Mode"].as_str() {
            Some("OFF") if minutes.is_null() => {}
            Some("FLEXIBLE") if minutes.as_u64().is_some_and(|m| (1..=1440).contains(&m)) => {}
            _ => {
                return Err(invalid(
                    "FlexibleTimeWindow needs Mode OFF, or FLEXIBLE with MaximumWindowInMinutes from 1 to 1440",
                ))
            }
        }
        let state = b["State"].as_str().unwrap_or("ENABLED");
        if !["ENABLED", "DISABLED"].contains(&state) {
            return Err(invalid("State must be ENABLED or DISABLED"));
        }
        let after = b["ActionAfterCompletion"].as_str().unwrap_or("NONE");
        if !["NONE", "DELETE"].contains(&after) {
            return Err(invalid("ActionAfterCompletion must be NONE or DELETE"));
        }
        if !b["KmsKeyArn"].is_null() {
            return Err(invalid(
                "MCLE does not support a customer KMS key for schedules",
            ));
        }
        let description = b["Description"].as_str().map(str::to_string);
        if description.as_ref().is_some_and(|d| d.len() > 512) {
            return Err(invalid("Description is longer than 512 characters"));
        }
        target::validate(&b["Target"])?;

        let now = self.host.clock.now();
        let start = start_ms.map_or(now, at_millis);
        // Occurrences from the moment of creation on; a one-time schedule already past still
        // runs once.
        let after_time = match parsed {
            Expression::At(_) => OffsetDateTime::UNIX_EPOCH,
            _ => now - time::Duration::milliseconds(1),
        };
        let next_ms = parsed
            .next(after_time, start)
            .map(millis)
            .filter(|n| end_ms.is_none_or(|e| *n <= e));
        let (account, region) = location(ctx);
        Ok(Schedule {
            arn: format!("arn:aws:scheduler:{region}:{account}:schedule/{group}/{name}"),
            name: name.into(),
            group: group.into(),
            expression: expression.into(),
            timezone: timezone.into(),
            start_ms,
            end_ms,
            description,
            state: state.into(),
            window: window.clone(),
            target: b["Target"].clone(),
            after_completion: after.into(),
            created_ms: millis(now),
            modified_ms: millis(now),
            client_token: b["ClientToken"].as_str().map(str::to_string),
            next_ms,
            version: 1,
        })
    }

    fn schedule_key(ctx: &RequestContext, input: &OpInput) -> (String, String) {
        let name = input.param("Name").unwrap_or_default();
        let group = input.query("groupName").unwrap_or("default");
        (
            format!("{}/{name}", Self::group_key(ctx, group)),
            name.to_string(),
        )
    }

    fn get_schedule(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        let (key, name) = Self::schedule_key(ctx, input);
        let s = self
            .schedules
            .get(&ctx.sandbox, &key)
            .ok_or_else(|| missing("Schedule", &name))?;
        let mut out = json!({
            "Arn": s.arn, "Name": s.name, "GroupName": s.group,
            "ScheduleExpression": s.expression, "ScheduleExpressionTimezone": s.timezone,
            "State": s.state, "FlexibleTimeWindow": s.window, "Target": s.target,
            "ActionAfterCompletion": s.after_completion,
            "CreationDate": seconds(s.created_ms),
            "LastModificationDate": seconds(s.modified_ms),
        });
        for (k, v) in [("StartDate", s.start_ms), ("EndDate", s.end_ms)] {
            if let Some(v) = v {
                out[k] = json!(seconds(v));
            }
        }
        if let Some(d) = s.description {
            out["Description"] = json!(d);
        }
        Ok(out)
    }

    fn delete_schedule(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        let (key, name) = Self::schedule_key(ctx, input);
        let _guard = self.lock();
        self.schedules
            .delete(&ctx.sandbox, &key)
            .ok_or_else(|| missing("Schedule", &name))?;
        Ok(json!({}))
    }

    fn list_schedules(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        let (account, region) = location(ctx);
        let group = input.query("ScheduleGroup");
        if let Some(g) = group {
            self.group(ctx, g)?;
        }
        let prefix = match group {
            Some(g) => format!("{account}/{region}/{g}/"),
            None => format!("{account}/{region}/"),
        };
        let name_prefix = input.query("NamePrefix").unwrap_or_default();
        let state = input.query("State");
        let items = self
            .schedules
            .list(&ctx.sandbox, &prefix)
            .into_iter()
            .filter(|(_, s)| s.name.starts_with(name_prefix) && state.is_none_or(|x| x == s.state))
            .collect();
        let (items, next) = page(input, items)?;
        let views = items
            .iter()
            .map(|s| {
                json!({
                    "Arn": s.arn, "Name": s.name, "GroupName": s.group, "State": s.state,
                    "CreationDate": seconds(s.created_ms),
                    "LastModificationDate": seconds(s.modified_ms),
                    "Target": {"Arn": s.target["Arn"]},
                })
            })
            .collect();
        Ok(listing("Schedules", views, next))
    }
}
