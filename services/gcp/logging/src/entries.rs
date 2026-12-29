use crate::filter::{self, Filter};
use crate::{Logging, METRIC};
use mcle_cloud_gcp::telemetry;
use mcle_engine_telemetry::{NewEvent, Range, Sample, SCOPE};
use mcle_sdk::util::{percent_decode, percent_encode};
use mcle_sdk::{error::ErrorKind, CloudError, OpInput, RequestContext, Scope};
use serde_json::{json, Map, Value};
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

const MAX_PAGE: usize = 1000;

fn invalid(msg: impl Into<String>) -> CloudError {
    CloudError::new(ErrorKind::InvalidArgument, msg)
}

fn iso_now(ctx: &Logging) -> String {
    ctx.host.clock.now().format(&Rfc3339).unwrap_or_default()
}

fn ms_of(ts: &str) -> Option<i64> {
    OffsetDateTime::parse(ts, &Rfc3339)
        .ok()
        .map(|t| (t.unix_timestamp_nanos() / 1_000_000) as i64)
}

/// `projects/p/logs/a%2Fb` → `("p", "a/b")`.
fn split_log_name(name: &str) -> Result<(String, String), CloudError> {
    let rest = name
        .strip_prefix("projects/")
        .ok_or_else(|| invalid(format!("Invalid log name: {name}")))?;
    let (project, id) = rest
        .split_once("/logs/")
        .ok_or_else(|| invalid(format!("Invalid log name: {name}")))?;
    if project.is_empty() || id.is_empty() {
        return Err(invalid(format!("Invalid log name: {name}")));
    }
    Ok((project.to_string(), percent_decode(id)))
}

fn group(project: &str, log: &str) -> String {
    format!("projects/{project}{SCOPE}{log}")
}

fn log_name(project: &str, log: &str) -> String {
    format!("projects/{project}/logs/{}", percent_encode(log))
}

fn page(input: &Value, query: Option<&str>) -> Result<(usize, usize), CloudError> {
    let size = input["pageSize"]
        .as_u64()
        .or_else(|| query.and_then(|q| q.parse().ok()))
        .map_or(50, |n| (n as usize).clamp(1, MAX_PAGE));
    Ok((size, 0))
}

fn offset(token: Option<&str>) -> Result<usize, CloudError> {
    match token {
        None | Some("") => Ok(0),
        Some(t) => t.parse().map_err(|_| invalid("Invalid page token.")),
    }
}

fn project_of(ctx: &RequestContext) -> String {
    match &ctx.scope {
        Scope::Gcp { project, .. } => project.clone(),
        _ => String::new(),
    }
}

impl Logging {
    pub(crate) fn entries(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let b = &input.body;
        match op {
            "entries.write" => self.write(ctx, b),
            "entries.list" => self.list(ctx, b),
            "projects.logs.list" => {
                let project = input.param("projectsId").unwrap_or_default().to_string();
                let logs = self.log_names(ctx, &project);
                let (size, _) = page(&Value::Null, input.query("pageSize"))?;
                let at = offset(input.query("pageToken"))?;
                let mut out =
                    json!({"logNames": logs.iter().skip(at).take(size).collect::<Vec<_>>()});
                if at + size < logs.len() {
                    out["nextPageToken"] = json!((at + size).to_string());
                }
                Ok(out)
            }
            "projects.logs.delete" => {
                let project = input.param("projectsId").unwrap_or_default();
                let log = percent_decode(input.param("logsId").unwrap_or_default());
                let g = group(project, &log);
                if !self.telemetry.groups(&ctx.sandbox).contains(&g) {
                    return Err(CloudError::new(
                        ErrorKind::NotFound,
                        format!("Log {} not found", log_name(project, &log)),
                    ));
                }
                self.telemetry.delete_group(&ctx.sandbox, &g);
                Ok(json!({}))
            }
            other => Err(CloudError::not_implemented("logging", other)),
        }
    }

    pub(crate) fn log_names(&self, ctx: &RequestContext, project: &str) -> Vec<String> {
        let prefix = format!("projects/{project}{SCOPE}");
        let mut logs: Vec<String> = self
            .telemetry
            .groups(&ctx.sandbox)
            .into_iter()
            .filter_map(|g| g.strip_prefix(&prefix).map(|l| log_name(project, l)))
            .collect();
        logs.sort();
        logs.dedup();
        logs
    }

    fn write(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let entries = b["entries"].as_array().cloned().unwrap_or_default();
        if entries.is_empty() {
            return Err(invalid("At least one log entry is required."));
        }
        let now = iso_now(self);
        let mut prepared = Vec::with_capacity(entries.len());
        for (i, e) in entries.into_iter().enumerate() {
            let Value::Object(mut e) = e else {
                return Err(invalid(format!("Log entry {i} is not an object.")));
            };
            let name = e
                .get("logName")
                .or(b.get("logName"))
                .and_then(Value::as_str)
                .ok_or_else(|| invalid(format!("Log entry {i} has no log name.")))?
                .to_string();
            let (project, log) = split_log_name(&name)?;
            e.insert("logName".into(), json!(log_name(&project, &log)));
            if !e.contains_key("resource") {
                e.insert(
                    "resource".into(),
                    b.get("resource")
                        .cloned()
                        .unwrap_or(json!({"type": "global"})),
                );
            }
            if let Some(Value::Object(common)) = b.get("labels") {
                let labels = e.entry("labels").or_insert_with(|| json!({}));
                if let Some(l) = labels.as_object_mut() {
                    for (k, v) in common {
                        l.entry(k.clone()).or_insert(v.clone());
                    }
                }
            }
            let ts = e
                .get("timestamp")
                .and_then(Value::as_str)
                .filter(|t| ms_of(t).is_some())
                .map_or_else(|| now.clone(), str::to_string);
            e.insert("timestamp".into(), json!(ts));
            e.insert("receiveTimestamp".into(), json!(now));
            if !e.contains_key("insertId") {
                e.insert(
                    "insertId".into(),
                    json!(self.host.ids.uuid().to_string().replace('-', "")[..14].to_string()),
                );
            }
            prepared.push((project, log, Value::Object(e)));
        }
        if b["dryRun"] == true {
            return Ok(json!({}));
        }
        for (project, log, e) in prepared {
            let time = e["timestamp"].as_str().and_then(ms_of).unwrap_or_default();
            self.apply_metrics(ctx, &project, &e, time)?;
            self.export(ctx, &project, &log, &e);
            if self.dropped(ctx, &project, &e) {
                continue;
            }
            let message = e
                .get("textPayload")
                .and_then(Value::as_str)
                .map(str::to_string)
                .or_else(|| e.get("jsonPayload").map(Value::to_string))
                .or_else(|| e.get("protoPayload").map(Value::to_string))
                .unwrap_or_default();
            let stream = e["resource"]["type"]
                .as_str()
                .unwrap_or("global")
                .to_string();
            let time_ms = e["timestamp"].as_str().and_then(ms_of).unwrap_or_default();
            self.telemetry
                .append(
                    &ctx.sandbox,
                    &group(&project, &log),
                    &stream,
                    vec![NewEvent {
                        time_ms,
                        message,
                        fields: e.clone(),
                    }],
                    true,
                )
                .map_err(|e| CloudError::internal(format!("{e:?}")))?;
        }
        Ok(json!({}))
    }

    /// Counts the entry in each of the project's log-based metrics whose filter it matches.
    fn apply_metrics(
        &self,
        ctx: &RequestContext,
        project: &str,
        e: &Value,
        time_ms: i64,
    ) -> Result<(), CloudError> {
        let prefix = format!("projects/{project}/metrics/");
        let metrics = self
            .generic
            .engine()
            .list_all_with_id_prefix(&ctx.sandbox, &prefix)
            .into_iter()
            .filter(|r| r.resource_type == METRIC && r.body["disabled"] != true);
        for m in metrics {
            let Ok(f) = filter::parse(m.body["filter"].as_str().unwrap_or_default()) else {
                continue;
            };
            if !filter::matches(&f, e) {
                continue;
            }
            let value = match m.body["valueExtractor"].as_str() {
                Some(x) => match filter::extract(x, e) {
                    Some(v) => match v
                        .as_f64()
                        .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
                    {
                        Some(n) => n,
                        None => continue,
                    },
                    None => continue,
                },
                None => 1.0,
            };
            let mut labels = Map::new();
            for (k, x) in m.body["labelExtractors"].as_object().into_iter().flatten() {
                if let Some(v) = x.as_str().and_then(|x| filter::extract(x, e)) {
                    labels.insert(
                        k.clone(),
                        json!(v.as_str().map_or_else(|| v.to_string(), str::to_string)),
                    );
                }
            }
            let short = m.id.rsplit('/').next().unwrap_or_default();
            let metric =
                json!({"type": format!("logging.googleapis.com/user/{short}"), "labels": labels});
            let id = telemetry::series_id(project, &metric, &e["resource"]);
            self.telemetry.put_metric(
                &ctx.sandbox,
                &id,
                None,
                vec![Sample::value(time_ms, value)],
            )?;
        }
        Ok(())
    }

    fn list(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let mut projects: Vec<String> = b["resourceNames"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter_map(|r| r.strip_prefix("projects/"))
            .map(|p| p.split('/').next().unwrap_or(p).to_string())
            .chain(
                b["projectIds"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|p| p.as_str().map(str::to_string)),
            )
            .collect();
        if projects.is_empty() {
            projects.push(project_of(ctx));
        }
        let f: Filter = filter::parse(b["filter"].as_str().unwrap_or_default())
            .map_err(|m| invalid(format!("Invalid filter: {m}")))?;
        let prefixes: Vec<String> = projects
            .iter()
            .map(|p| format!("projects/{p}{SCOPE}"))
            .collect();
        let want = |g: &str, _: &str| prefixes.iter().any(|p| g.starts_with(p));
        let mut hits = self
            .telemetry
            .search(&ctx.sandbox, &want, Range::default(), &|e| {
                filter::matches(&f, &e.fields)
            });
        let order = b["orderBy"]
            .as_str()
            .unwrap_or("timestamp asc")
            .to_lowercase();
        if order.ends_with("desc") {
            hits.reverse();
        } else if !order.starts_with("timestamp") {
            return Err(invalid(format!("Invalid orderBy: {order}")));
        }
        let (size, _) = page(b, None)?;
        let at = offset(b["pageToken"].as_str())?;
        let entries: Vec<Value> = hits
            .iter()
            .skip(at)
            .take(size)
            .map(|(_, _, e)| e.fields.clone())
            .collect();
        let mut out = json!({ "entries": entries });
        if at + size < hits.len() {
            out["nextPageToken"] = json!((at + size).to_string());
        }
        Ok(out)
    }
}
