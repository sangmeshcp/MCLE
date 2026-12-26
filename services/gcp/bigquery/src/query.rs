//! Queries and rows, forwarded to the BigQuery emulator. Datasets and tables are MCLE's own
//! records, mirrored onto the emulator before a call needs them.

use crate::{invalid, not_found, BigQuery, BASE, DATASET, TABLE};
use mcle_cloud_gcp::emulator;
use mcle_engine_dbserver::{DbServers, Endpoint, Engine, Spec};
use mcle_engine_upstream::http;
use mcle_sdk::crud::CrudTarget;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::util::percent_encode;
use mcle_sdk::{
    CallTarget, CloudError, CloudId, InternalCall, OpInput, OpOutput, RequestContext, ResourceId,
    SandboxId,
};
use serde_json::{json, Value};
use std::collections::HashSet;

/// Which emulator a sandbox's project is on.
const HOLDER: &str = "bq_engine";
const JOB: &str = "bq_job";
/// The largest answer taken from the emulator.
const MAX_REPLY: usize = 64 << 20;

/// What has been created on one emulator for a sandbox's project.
#[derive(Clone)]
pub(crate) struct Mirror {
    id: String,
    key: String,
    endpoint: Endpoint,
    datasets: HashSet<String>,
    tables: HashSet<(String, String)>,
}

/// Whether a statement can only read: it starts with `SELECT` or `WITH` and is the only one.
fn read_only(sql: &str) -> bool {
    let mut rest = sql.trim_start();
    loop {
        rest = if let Some(r) = rest.strip_prefix("/*") {
            r.split_once("*/").map_or("", |(_, r)| r)
        } else if rest.starts_with("--") || rest.starts_with('#') {
            rest.split_once('\n').map_or("", |(_, r)| r)
        } else if let Some(r) = rest.strip_prefix('(') {
            r
        } else {
            break;
        }
        .trim_start();
    }
    let word: String = rest
        .chars()
        .take_while(char::is_ascii_alphabetic)
        .collect::<String>()
        .to_ascii_uppercase();
    let one = !rest
        .trim_end_matches(|c: char| c == ';' || c.is_whitespace())
        .contains(';');
    one && matches!(word.as_str(), "SELECT" | "WITH")
}

fn valid_project(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 100
        && id.starts_with(|c: char| c.is_ascii_alphanumeric())
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'.' | b':' | b'_'))
}

/// Points the links of an answer at BigQuery, not at the emulator. The emulator names a bad
/// statement with a reason that clients retry, so that is changed too.
fn relink(reply: &mut Value, project: &str) {
    if let Some(status) = reply
        .get_mut("status")
        .filter(|s| s["errorResult"].is_object())
    {
        status["errorResult"]["reason"] = json!("invalidQuery");
        for e in status["errors"].as_array_mut().into_iter().flatten() {
            e["reason"] = json!("invalidQuery");
        }
    }
    if let Some(id) = reply["jobReference"]["jobId"].as_str() {
        if reply.get("selfLink").is_some() {
            reply["selfLink"] = json!(format!("{BASE}/projects/{project}/jobs/{id}"));
        }
    }
}

async fn call(
    endpoint: &Endpoint,
    method: &str,
    path: &str,
    body: Option<&Value>,
) -> Result<Value, CloudError> {
    let server = (endpoint.host.as_str(), endpoint.port);
    let target = format!("/bigquery/v2/{path}");
    let bytes = body.map(|b| b.to_string()).unwrap_or_default();
    let (status, answer) = http(server, method, &target, bytes.into(), MAX_REPLY).await?;
    let value: Value = if answer.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(&answer)
            .map_err(|_| CloudError::internal("the emulator's answer was not JSON"))?
    };
    if status < 300 {
        return Ok(value);
    }
    let message = value["error"]["message"]
        .as_str()
        .unwrap_or("the emulator refused the request")
        .to_string();
    let (kind, reason) = match status {
        404 => (ErrorKind::NotFound, "notFound"),
        409 => (ErrorKind::Conflict, "duplicate"),
        // The emulator answers 500 to statements it cannot run, which clients would retry.
        _ => (ErrorKind::InvalidArgument, "invalidQuery"),
    };
    Err(CloudError::new(kind, message).with_code(reason))
}

impl BigQuery {
    fn mirrors(&self) -> std::sync::MutexGuard<'_, crate::Mirrors> {
        self.mirrors.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn holder_id(&self, sb: &SandboxId, project: &str) -> Result<Option<String>, CloudError> {
        Ok(self
            .engine
            .get(sb, HOLDER, project)
            .map(|r| r.body["id"].as_str().unwrap_or_default().to_string()))
    }

    /// Drops what a reset or an expired sandbox left on emulators.
    pub(crate) async fn sweep(&self) {
        let held: Vec<_> = self
            .mirrors()
            .held
            .iter()
            .map(|(k, m)| (k.clone(), m.clone()))
            .collect();
        for ((sb, project), mirror) in held {
            if matches!(self.holder_id(&sb, &project), Ok(Some(id)) if id == mirror.id) {
                continue;
            }
            if mirror.endpoint.external {
                for ds in &mirror.datasets {
                    let path = format!("projects/{project}/datasets/{ds}?deleteContents=true");
                    if let Err(e) = call(&mirror.endpoint, "DELETE", &path, None).await {
                        tracing::warn!("dropping dataset {ds} from the emulator: {}", e.message);
                    }
                }
            } else {
                DbServers::of(&self.host).release(&mirror.key).await;
            }
            self.mirrors().held.remove(&(sb, project));
        }
    }

    /// Removes a deleted dataset, or one of its tables, from the emulator.
    pub(crate) async fn unmirror(
        &self,
        ctx: &RequestContext,
        project: &str,
        ds: &str,
        table: Option<&str>,
    ) {
        let key = (ctx.sandbox.clone(), project.to_string());
        let found = {
            let mut mirrors = self.mirrors();
            let Some(m) = mirrors.held.get_mut(&key) else {
                return;
            };
            let had = match table {
                Some(t) => m.tables.remove(&(ds.to_string(), t.to_string())),
                None => {
                    m.tables.retain(|(d, _)| d != ds);
                    m.datasets.remove(ds)
                }
            };
            had.then(|| m.endpoint.clone())
        };
        let Some(endpoint) = found else { return };
        let path = match table {
            Some(t) => format!("projects/{project}/datasets/{ds}/tables/{t}"),
            None => format!("projects/{project}/datasets/{ds}?deleteContents=true"),
        };
        if let Err(e) = call(&endpoint, "DELETE", &path, None).await {
            tracing::warn!("dropping {path} from the emulator: {}", e.message);
        }
    }

    /// The emulator holding this project, with its datasets and tables created.
    async fn emulator(&self, ctx: &RequestContext, project: &str) -> Result<Endpoint, CloudError> {
        if !valid_project(project) {
            return Err(invalid(format!("Invalid project ID \"{project}\".")));
        }
        let sb = &ctx.sandbox;
        let id = match self.holder_id(sb, project)? {
            Some(id) => id,
            None => {
                let target = CrudTarget {
                    id: project.to_string(),
                    name: project.to_string(),
                    parent: String::new(),
                };
                let body = json!({ "id": emulator::engine_id(&self.host) });
                self.engine.create(sb, HOLDER, &target, body)?;
                self.holder_id(sb, project)?.unwrap_or_default()
            }
        };
        let key = format!("gcp-bigquery/{}/{project}/{id}", sb.0);
        let spec = Spec::new(Engine::Bigquery).database(project);
        let endpoint = emulator::server(&self.host, "BigQuery query", &key, &spec).await?;
        if endpoint.external {
            // One emulator has one namespace: it serves the first sandbox and project to ask.
            let owner = (sb.clone(), project.to_string());
            let mut mirrors = self.mirrors();
            let claim = mirrors.claim.get_or_insert_with(|| owner.clone());
            if *claim != owner || endpoint.database != project {
                return Err(CloudError::new(
                    ErrorKind::InvalidArgument,
                    "MCLE: the external BigQuery emulator serves one project of one sandbox; \
                     use --sidecars for one emulator each",
                )
                .with_code("invalid"));
            }
        }

        let map_key = (sb.clone(), project.to_string());
        let mut mirror = self
            .mirrors()
            .held
            .get(&map_key)
            .cloned()
            .unwrap_or_else(|| Mirror {
                id: id.clone(),
                key,
                endpoint: endpoint.clone(),
                datasets: HashSet::new(),
                tables: HashSet::new(),
            });
        let base = format!("projects/{project}/datasets");
        let listed = call(&endpoint, "GET", &base, None).await?;
        let there: HashSet<&str> = listed["datasets"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|d| d["datasetReference"]["datasetId"].as_str())
            .collect();
        if mirror.datasets.iter().any(|d| !there.contains(d.as_str())) {
            // The emulator was restarted.
            mirror.datasets.clear();
            mirror.tables.clear();
        }
        for dataset in self.engine.list(sb, DATASET, &format!("{project}:")) {
            let ds = dataset.name.clone();
            if !mirror.datasets.contains(&ds) {
                let body = json!({"datasetReference": dataset.body["datasetReference"]});
                if !there.contains(ds.as_str()) {
                    call(&endpoint, "POST", &base, Some(&body)).await?;
                }
                mirror.datasets.insert(ds.clone());
            }
            let mut tables = self.engine.list(sb, TABLE, &format!("{project}:{ds}."));
            // A view may read a table made before it.
            tables.sort_by_key(|t| (t.body["type"] == "VIEW", t.body["creationTime"].to_string()));
            for table in tables {
                let entry = (ds.clone(), table.name.clone());
                if mirror.tables.contains(&entry) {
                    continue;
                }
                let mut body = json!({});
                for field in ["tableReference", "schema", "view", "description"] {
                    if !table.body[field].is_null() {
                        body[field] = table.body[field].clone();
                    }
                }
                let path = format!("{base}/{ds}/tables");
                // One table the emulator cannot hold must not stop every query.
                match call(&endpoint, "POST", &path, Some(&body)).await {
                    Ok(_) => {
                        mirror.tables.insert(entry);
                    }
                    Err(e) => tracing::warn!("table {} on the emulator: {}", table.id, e.message),
                }
            }
        }
        self.mirrors().held.insert(map_key, mirror);
        Ok(endpoint)
    }

    /// A query needs to read data, and one that can change it more than that.
    async fn check_query(
        &self,
        ctx: &RequestContext,
        project: &str,
        writes: bool,
    ) -> Result<(), CloudError> {
        self.check(ctx, project, "jobs.queryRead").await?;
        if writes {
            self.check(ctx, project, "jobs.queryWrite").await?;
        }
        Ok(())
    }

    /// Judges the caller on an operation that stands for a permission.
    async fn check(&self, ctx: &RequestContext, project: &str, op: &str) -> Result<(), CloudError> {
        let call = InternalCall {
            cloud: CloudId::GCP,
            target: CallTarget::Op {
                service: "bigquery".into(),
                op: op.into(),
                path_params: vec![("projectsId".into(), project.into())],
            },
            sandbox: ctx.sandbox.clone(),
            principal: ctx.principal.clone(),
            scope: ctx.scope.clone(),
            query: Vec::new(),
            headers: Vec::new(),
            body: json!({}),
            raw: Default::default(),
            origin: ResourceId::GcpName {
                service: Some("bigquery.googleapis.com".into()),
                path: format!("projects/{project}"),
            },
            depth: 1,
        };
        self.host.invoker()?.call(call).await.map(|_| ())
    }

    fn job(&self, ctx: &RequestContext, project: &str, job: &str) -> Result<Value, CloudError> {
        let key = format!("{project}:{job}");
        let what = format!("Job {key}");
        Ok(self.get(ctx, JOB, &key, &what)?.body)
    }

    fn record_job(
        &self,
        ctx: &RequestContext,
        project: &str,
        job: &Value,
    ) -> Result<(), CloudError> {
        let Some(id) = job["jobReference"]["jobId"].as_str() else {
            return Ok(());
        };
        let target = CrudTarget {
            id: format!("{project}:{id}"),
            name: id.to_string(),
            parent: format!("{project}:"),
        };
        self.engine
            .create(&ctx.sandbox, JOB, &target, job.clone())?;
        Ok(())
    }

    /// Whether `ds.table` holds the result of a job of this sandbox.
    fn is_result(&self, sb: &SandboxId, project: &str, ds: &str, table: &str) -> bool {
        self.engine
            .list(sb, JOB, &format!("{project}:"))
            .iter()
            .any(|j| {
                let d = &j.body["configuration"]["query"]["destinationTable"];
                d["datasetId"] == ds && d["tableId"] == table
            })
    }

    pub(crate) async fn query_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let project = input.param("projectsId").unwrap_or_default();
        let ds = input.param("datasetsId").unwrap_or_default();
        let table = input.param("tablesId").unwrap_or_default();
        let query: Vec<String> = input
            .query
            .iter()
            .map(|(k, v)| format!("{}={}", percent_encode(k), percent_encode(v)))
            .collect();
        let query = match query.is_empty() {
            true => String::new(),
            false => format!("?{}", query.join("&")),
        };
        let body = &input.body;
        Ok(OpOutput::json(match op {
            // A check made as an operation of its own.
            "jobs.queryRead" | "jobs.queryWrite" => json!({}),
            "jobs.list" => {
                let jobs: Vec<Value> = self
                    .engine
                    .list(&ctx.sandbox, JOB, &format!("{project}:"))
                    .into_iter()
                    .map(|r| r.body)
                    .collect();
                json!({"kind": "bigquery#jobList", "jobs": jobs})
            }
            // Every recorded job has finished, so there is nothing left to stop.
            "jobs.cancel" => {
                let job = self.job(ctx, project, input.param("jobsId").unwrap_or_default())?;
                json!({"kind": "bigquery#jobCancelResponse", "job": job})
            }
            "jobs.delete" => {
                let id = input.param("jobsId").unwrap_or_default();
                self.job(ctx, project, id)?;
                self.engine
                    .delete(&ctx.sandbox, JOB, &format!("{project}:{id}"));
                return Ok(OpOutput::empty(204));
            }
            "jobs.query" => {
                let sql = body["query"].as_str().unwrap_or_default();
                self.check_query(ctx, project, !read_only(sql)).await?;
                let endpoint = self.emulator(ctx, project).await?;
                let path = format!("projects/{project}/queries");
                let reply = call(&endpoint, "POST", &path, Some(body)).await?;
                let job = json!({
                    "kind": "bigquery#job",
                    "jobReference": reply["jobReference"],
                    "configuration": {"jobType": "QUERY", "query": {"query": sql}},
                    "status": {"state": "DONE"},
                });
                self.record_job(ctx, project, &job)?;
                reply
            }
            "jobs.insert" => {
                let config = &body["configuration"];
                let Some(sql) = config["query"]["query"].as_str() else {
                    return Err(CloudError::new(
                        ErrorKind::NotImplemented,
                        "MCLE: only query jobs are implemented",
                    ));
                };
                let writes = !read_only(sql) || !config["query"]["destinationTable"].is_null();
                self.check_query(ctx, project, writes).await?;
                if let Some(id) = body["jobReference"]["jobId"].as_str() {
                    if self
                        .engine
                        .get(&ctx.sandbox, JOB, &format!("{project}:{id}"))
                        .is_some()
                    {
                        return Err(CloudError::new(
                            ErrorKind::Conflict,
                            format!("Already Exists: Job {project}:{id}"),
                        )
                        .with_code("duplicate"));
                    }
                }
                let endpoint = self.emulator(ctx, project).await?;
                let path = format!("projects/{project}/jobs");
                let mut reply = call(&endpoint, "POST", &path, Some(body)).await?;
                relink(&mut reply, project);
                self.record_job(ctx, project, &reply)?;
                reply
            }
            "jobs.get" | "jobs.getQueryResults" => {
                let job = match op {
                    "jobs.get" => input.param("jobsId"),
                    _ => input.param("queriesId"),
                }
                .unwrap_or_default();
                let recorded = self.job(ctx, project, job)?;
                // The emulator forgets why a job failed.
                if op == "jobs.get" && recorded["status"]["errorResult"].is_object() {
                    return Ok(OpOutput::json(recorded));
                }
                let endpoint = self.emulator(ctx, project).await?;
                let kind = if op == "jobs.get" { "jobs" } else { "queries" };
                let path = format!("projects/{project}/{kind}/{}{query}", percent_encode(job));
                let mut reply = call(&endpoint, "GET", &path, None).await?;
                relink(&mut reply, project);
                reply
            }
            "tabledata.insertAll" | "tabledata.list" => {
                let known = self
                    .engine
                    .get(&ctx.sandbox, TABLE, &format!("{project}:{ds}.{table}"))
                    .is_some();
                let result =
                    op == "tabledata.list" && self.is_result(&ctx.sandbox, project, ds, table);
                if !known && !result {
                    return Err(not_found(&format!("Table {project}:{ds}.{table}")));
                }
                let endpoint = self.emulator(ctx, project).await?;
                let data = format!("projects/{project}/datasets/{ds}/tables/{table}");
                match op {
                    "tabledata.list" => {
                        call(&endpoint, "GET", &format!("{data}/data{query}"), None).await?
                    }
                    _ => {
                        let path = format!("{data}/insertAll");
                        call(&endpoint, "POST", &path, Some(body)).await?
                    }
                }
            }
            _ => return Err(CloudError::not_implemented("bigquery", op)),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::read_only;

    #[test]
    fn only_a_single_select_is_read_only() {
        for sql in [
            "SELECT 1",
            " -- DROP\n select * from t;",
            "/* a */ (WITH a AS (SELECT 1) SELECT * FROM a)",
        ] {
            assert!(read_only(sql), "{sql}");
        }
        for sql in [
            "DELETE FROM t WHERE true",
            "/* SELECT */ DROP TABLE t",
            "SELECT 1; DROP TABLE t",
            "# SELECT\nINSERT t VALUES (1)",
            "/* SELECT",
            "",
        ] {
            assert!(!read_only(sql), "{sql}");
        }
    }
}
