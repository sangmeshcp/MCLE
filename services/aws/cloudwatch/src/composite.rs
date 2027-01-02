//! Composite alarms: alarms whose state is a rule over the states of other alarms. They are alarm
//! records carrying `AlarmRule`, so state, history, actions and tags work as for metric alarms.

use crate::metrics::iso;
use crate::{err, num, parent, CloudWatch, ALARM};
use mcle_sdk::crud::{CrudRecord, CrudTarget};
use mcle_sdk::{error::ErrorKind, CloudError, RequestContext, Scope};
use serde_json::{json, Map, Value};

const MAX_DEPTH: usize = 16;

fn invalid(message: impl Into<String>) -> CloudError {
    err(ErrorKind::InvalidArgument, "ValidationError", message)
}

#[derive(Debug)]
enum Expr {
    Constant(bool),
    State(&'static str, String),
    Not(Box<Expr>),
    And(Box<Expr>, Box<Expr>),
    Or(Box<Expr>, Box<Expr>),
}

impl Expr {
    fn eval(&self, state: &dyn Fn(&str) -> String) -> bool {
        match self {
            Expr::Constant(b) => *b,
            Expr::State(want, name) => state(name) == *want,
            Expr::Not(e) => !e.eval(state),
            Expr::And(a, b) => a.eval(state) && b.eval(state),
            Expr::Or(a, b) => a.eval(state) || b.eval(state),
        }
    }

    fn names<'a>(&'a self, out: &mut Vec<&'a str>) {
        match self {
            Expr::Constant(_) => {}
            Expr::State(_, name) => out.push(name),
            Expr::Not(e) => e.names(out),
            Expr::And(a, b) | Expr::Or(a, b) => {
                a.names(out);
                b.names(out);
            }
        }
    }
}

fn bad_rule(why: &str) -> CloudError {
    invalid(format!("Invalid AlarmRule: {why}"))
}

struct Parser<'a> {
    rest: &'a str,
}

impl Parser<'_> {
    fn eat(&mut self, token: &str) -> bool {
        let rest = self.rest.trim_start();
        let Some(after) = rest.strip_prefix(token) else {
            return false;
        };
        let word = token.chars().all(|c| c.is_ascii_uppercase() || c == '_');
        if word && after.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_') {
            return false;
        }
        self.rest = after;
        true
    }

    fn or(&mut self, depth: usize) -> Result<Expr, CloudError> {
        let mut left = self.and(depth)?;
        while self.eat("OR") {
            left = Expr::Or(Box::new(left), Box::new(self.and(depth)?));
        }
        Ok(left)
    }

    fn and(&mut self, depth: usize) -> Result<Expr, CloudError> {
        let mut left = self.unary(depth)?;
        while self.eat("AND") {
            left = Expr::And(Box::new(left), Box::new(self.unary(depth)?));
        }
        Ok(left)
    }

    fn unary(&mut self, depth: usize) -> Result<Expr, CloudError> {
        if depth > MAX_DEPTH {
            return Err(bad_rule("it nests too deeply"));
        }
        if self.eat("NOT") {
            return Ok(Expr::Not(Box::new(self.unary(depth + 1)?)));
        }
        if self.eat("(") {
            let inner = self.or(depth + 1)?;
            if !self.eat(")") {
                return Err(bad_rule("unbalanced parentheses"));
            }
            return Ok(inner);
        }
        if self.eat("TRUE") {
            return Ok(Expr::Constant(true));
        }
        if self.eat("FALSE") {
            return Ok(Expr::Constant(false));
        }
        if self.eat("AT_LEAST") {
            return Err(bad_rule("MCLE does not support AT_LEAST"));
        }
        for (function, state) in [
            ("ALARM", "ALARM"),
            ("OK", "OK"),
            ("INSUFFICIENT_DATA", "INSUFFICIENT_DATA"),
        ] {
            if self.eat(function) {
                return Ok(Expr::State(state, self.argument()?));
            }
        }
        Err(bad_rule("expected a state function, TRUE or FALSE"))
    }

    /// `(name)`, `("name")` or either with the alarm's ARN.
    fn argument(&mut self) -> Result<String, CloudError> {
        if !self.eat("(") {
            return Err(bad_rule("a state function needs (alarm)"));
        }
        let rest = self.rest.trim_start();
        let (name, after) = match rest.strip_prefix('"') {
            Some(quoted) => quoted.split_once('"'),
            None => rest.find(')').map(|at| (rest[..at].trim(), &rest[at..])),
        }
        .ok_or_else(|| bad_rule("unterminated alarm name"))?;
        self.rest = after;
        if !self.eat(")") {
            return Err(bad_rule("unbalanced parentheses"));
        }
        let name = name
            .split_once(":alarm:")
            .filter(|_| name.starts_with("arn:"))
            .map_or(name, |(_, n)| n);
        if name.is_empty() {
            return Err(bad_rule("an alarm name is empty"));
        }
        Ok(name.to_string())
    }
}

fn parse(rule: &str) -> Result<Expr, CloudError> {
    let mut parser = Parser { rest: rule };
    let expr = parser.or(0)?;
    if !parser.rest.trim().is_empty() {
        return Err(bad_rule("unexpected text after the expression"));
    }
    Ok(expr)
}

fn alarm_arn(ctx: &RequestContext, name: &str) -> String {
    let (account, region) = match &ctx.scope {
        Scope::Aws { account, region } => (account.as_str(), region.as_str()),
        _ => ("000000000000", "us-east-1"),
    };
    format!("arn:aws:cloudwatch:{region}:{account}:alarm:{name}")
}

fn view(ctx: &RequestContext, rec: &CrudRecord) -> Value {
    let mut out: Map<String, Value> = rec.body.as_object().cloned().unwrap_or_default();
    out.retain(|k, v| !k.starts_with('_') && !v.is_null());
    out.insert("AlarmArn".into(), json!(alarm_arn(ctx, &rec.name)));
    Value::Object(out)
}

fn children(rec: &CrudRecord) -> Vec<String> {
    let mut names = Vec::new();
    let expr = rec.body["AlarmRule"].as_str().map(parse);
    if let Some(Ok(expr)) = &expr {
        expr.names(&mut names);
    }
    names.into_iter().map(str::to_string).collect()
}

impl CloudWatch {
    pub(crate) fn put_composite(&self, ctx: &RequestContext, b: &Value) -> Result<(), CloudError> {
        let name = b["AlarmName"]
            .as_str()
            .filter(|n| !n.is_empty() && n.len() <= 255)
            .ok_or_else(|| invalid("AlarmName is required."))?;
        let rule = b["AlarmRule"]
            .as_str()
            .filter(|r| !r.is_empty() && r.len() <= 10_240)
            .ok_or_else(|| invalid("AlarmRule is required."))?;
        for member in [
            "ActionsSuppressor",
            "ActionsSuppressorWaitPeriod",
            "ActionsSuppressorExtensionPeriod",
        ] {
            if !b[member].is_null() {
                return Err(invalid(format!("MCLE does not support {member}.")));
            }
        }
        let expr = parse(rule)?;
        let mut referenced = Vec::new();
        expr.names(&mut referenced);
        let engine = self.generic.engine();
        let id = |n: &str| format!("{}/{n}", parent(ctx));
        for child in referenced {
            if child != name && engine.get(&ctx.sandbox, ALARM, &id(child)).is_none() {
                return Err(invalid(format!("Alarm {child} does not exist.")));
            }
        }
        let existing = engine.get(&ctx.sandbox, ALARM, &id(name));
        if existing
            .as_ref()
            .is_some_and(|r| r.body["AlarmRule"].is_null())
        {
            return Err(invalid(format!("{name} is a metric alarm.")));
        }
        let now = iso(self.telemetry.now_ms());
        let mut body = json!({
            "AlarmName": name,
            "AlarmRule": rule,
            "ActionsEnabled": b["ActionsEnabled"] != false && b["ActionsEnabled"] != "false",
            "OKActions": [], "AlarmActions": [], "InsufficientDataActions": [],
            "StateValue": "INSUFFICIENT_DATA",
            "StateReason": "Unchecked: Initial alarm creation",
            "StateUpdatedTimestamp": now,
            "AlarmConfigurationUpdatedTimestamp": now,
        });
        for member in [
            "AlarmDescription",
            "OKActions",
            "AlarmActions",
            "InsufficientDataActions",
        ] {
            if !b[member].is_null() {
                body[member] = b[member].clone();
            }
        }
        match existing {
            Some(old) => {
                for kept in [
                    "StateValue",
                    "StateReason",
                    "StateReasonData",
                    "StateUpdatedTimestamp",
                    "StateTransitionedTimestamp",
                    // Where the generic tag operations keep them.
                    "_Tags",
                ] {
                    body[kept] = old.body[kept].clone();
                }
                engine.replace(&ctx.sandbox, old, body)?;
            }
            None => {
                if let Some(tags) = b["Tags"].as_array() {
                    body["_Tags"] = json!(tags);
                }
                let target = CrudTarget {
                    id: id(name),
                    name: name.into(),
                    parent: parent(ctx),
                };
                engine.create(&ctx.sandbox, ALARM, &target, body)?;
            }
        }
        self.evaluate_composites(ctx)?;
        Ok(())
    }

    /// Brings every composite alarm in line with its children, following chains of composites.
    pub(crate) fn evaluate_composites(&self, ctx: &RequestContext) -> Result<(), CloudError> {
        for _ in 0..MAX_DEPTH {
            let alarms = self.alarms(ctx);
            let mut changed = false;
            for rec in &alarms {
                let Some(expr) = rec.body["AlarmRule"].as_str().and_then(|r| parse(r).ok()) else {
                    continue;
                };
                let state_of = |name: &str| {
                    alarms
                        .iter()
                        .find(|a| a.name == name)
                        .and_then(|a| a.body["StateValue"].as_str())
                        .unwrap_or("INSUFFICIENT_DATA")
                        .to_string()
                };
                let mut names = Vec::new();
                expr.names(&mut names);
                let seen = json!(names.iter().map(|n| state_of(n)).collect::<Vec<_>>());
                // A state set by SetAlarmState holds until a child changes state.
                if rec.body["_Children"] == seen {
                    continue;
                }
                let in_alarm = expr.eval(&state_of);
                let mut body = rec.body.clone();
                body["_Children"] = seen;
                let saved = self
                    .generic
                    .engine()
                    .replace(&ctx.sandbox, rec.clone(), body)?;
                let state = if in_alarm { "ALARM" } else { "OK" };
                let reason = format!("The AlarmRule evaluated to {in_alarm}");
                self.transition(ctx, saved, state, &reason, None)?;
                changed = true;
            }
            if !changed {
                break;
            }
        }
        Ok(())
    }

    /// `DescribeAlarms` when composite alarms can be part of the answer.
    pub(crate) fn describe_with_composites(
        &self,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let all = self.alarms(ctx);
        let named = |rec: &CrudRecord| {
            b["AlarmNames"]
                .as_array()
                .is_none_or(|n| n.iter().any(|n| n.as_str() == Some(rec.name.as_str())))
        };
        let types = b["AlarmTypes"].as_array();
        let wanted = |kind: &str| match types {
            Some(t) => t.iter().any(|t| t == kind),
            None => kind == "MetricAlarm",
        };
        let related = match (
            b["ChildrenOfAlarmName"].as_str(),
            b["ParentsOfAlarmName"].as_str(),
        ) {
            (None, None) => None,
            (Some(parent_name), None) => Some(
                all.iter()
                    .find(|a| a.name == parent_name)
                    .map(children)
                    .unwrap_or_default(),
            ),
            (None, Some(child)) => Some(
                all.iter()
                    .filter(|a| children(a).iter().any(|c| c == child))
                    .map(|a| a.name.clone())
                    .collect(),
            ),
            _ => {
                return Err(invalid(
                    "Give only one of ChildrenOfAlarmName and ParentsOfAlarmName.",
                ))
            }
        };
        let prefix = b["AlarmNamePrefix"].as_str().unwrap_or_default();
        let state = b["StateValue"].as_str();
        let action = b["ActionPrefix"].as_str();
        let mut found: Vec<&CrudRecord> = all
            .iter()
            .filter(|r| match &related {
                // These two list alarms of either kind.
                Some(names) => names.contains(&r.name),
                None => {
                    let composite = !r.body["AlarmRule"].is_null();
                    wanted(if composite {
                        "CompositeAlarm"
                    } else {
                        "MetricAlarm"
                    }) && named(r)
                        && r.name.starts_with(prefix)
                        && state.is_none_or(|s| r.body["StateValue"] == s)
                        && action.is_none_or(|p| {
                            ["AlarmActions", "OKActions", "InsufficientDataActions"]
                                .iter()
                                .flat_map(|f| r.body[*f].as_array().into_iter().flatten())
                                .any(|a| a.as_str().is_some_and(|a| a.starts_with(p)))
                        })
                }
            })
            .collect();
        found.sort_by(|a, b| a.name.cmp(&b.name));
        let start: usize = match b["NextToken"].as_str() {
            Some(t) => t.parse().map_err(|_| invalid("Invalid NextToken."))?,
            None => 0,
        };
        let size = num(&b["MaxRecords"]).map_or(50, |n| n.clamp(1.0, 100.0) as usize);
        let (composites, metrics): (Vec<&CrudRecord>, Vec<&CrudRecord>) = found
            .iter()
            .skip(start)
            .take(size)
            .partition(|r| !r.body["AlarmRule"].is_null());
        let views = |list: Vec<&CrudRecord>| -> Vec<Value> {
            list.into_iter().map(|r| view(ctx, r)).collect()
        };
        let mut out = json!({
            "CompositeAlarms": views(composites),
            "MetricAlarms": views(metrics),
        });
        if start + size < found.len() {
            out["NextToken"] = json!((start + size).to_string());
        }
        Ok(out)
    }
}
