//! Real queries, off unless `MCLE_ATHENA_QUERIES=trino` and `--sidecars` are both set: Trino reads
//! the Glue Data Catalog and S3 through MCLE. Trino approximates Athena; it is not the same
//! engine.

use crate::{invalid, location, page, text};
use bytes::Bytes;
use mcle_cloud_aws::sessions;
use mcle_cloud_aws::workload::{self, Identity};
use mcle_engine_compute::{
    app, ingress, staged::Staged, Compute, ComputeEngine, Restart, WorkloadSpec,
};
use mcle_sdk::traits::ImageRef;
use mcle_sdk::{CloudError, Host, OpInput, OpOutput, RequestContext, SandboxId, Store};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, Once};
use std::time::{Duration, Instant};

const DEFAULT_IMAGE: &str = "trinodb/trino:484";
const PORT: u16 = 8080;
const CATALOG_DIR: &str = "/etc/trino/catalog";
const EXECUTION: &str = "queryexecution";
const STARTUP: Duration = Duration::from_secs(300);
const REQUEST: Duration = Duration::from_secs(60);
const MAX_ROWS: usize = 50_000;
/// Each Trino holds gigabytes; callers beyond this take over the oldest one.
const MAX_ENGINES: usize = 2;
/// Less than the lifetime of the credentials a Trino is started with.
const ENGINE_SECONDS: f64 = 11.0 * 3600.0;
const CREDENTIALS_SECONDS: i64 = 12 * 3600;

/// Glue and S3 are MCLE's; the endpoint and credentials come from the environment, so no secret
/// is written to a file.
const CATALOG: &str = "connector.name=hive
hive.metastore=glue
hive.metastore.glue.region=${ENV:AWS_REGION}
hive.metastore.glue.endpoint-url=${ENV:AWS_ENDPOINT_URL}
hive.metastore.glue.aws-access-key=${ENV:AWS_ACCESS_KEY_ID}
hive.metastore.glue.aws-secret-key=${ENV:AWS_SECRET_ACCESS_KEY}
hive.non-managed-table-writes-enabled=true
fs.s3.enabled=true
s3.endpoint=${ENV:AWS_ENDPOINT_URL}
s3.region=${ENV:AWS_REGION}
s3.path-style-access=true
s3.aws-access-key=${ENV:AWS_ACCESS_KEY_ID}
s3.aws-secret-key=${ENV:AWS_SECRET_ACCESS_KEY}
";

pub(crate) fn enabled() -> bool {
    std::env::var("MCLE_ATHENA_QUERIES").is_ok_and(|v| v == "trino")
}

struct Engine {
    key: String,
    sb: SandboxId,
    started: f64,
    _files: Staged,
}

pub(crate) struct Queries {
    host: Host,
    records: Store<Value>,
    engines: Mutex<Vec<Engine>>,
    /// Queries a task of this process is running.
    active: Mutex<HashSet<String>>,
    /// Serialises changes of a record's state.
    changes: Mutex<()>,
}

struct Run {
    sb: SandboxId,
    record: String,
    id: String,
    engine: String,
    sql: String,
    database: String,
    identity: Identity,
    output: (String, String),
    cutoff: Option<u64>,
}

/// What Trino answered.
#[derive(Default)]
struct Answer {
    columns: Vec<Value>,
    rows: Vec<Vec<Value>>,
    scanned: u64,
    updated: Option<u64>,
}

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

fn record_key(account: &str, region: &str, id: &str) -> String {
    format!("{account}/{region}/{EXECUTION}/{id}")
}

fn statement_type(sql: &str) -> &'static str {
    let first = sql
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    match first.as_str() {
        "CREATE" | "DROP" | "ALTER" => "DDL",
        "SHOW" | "DESCRIBE" | "DESC" | "EXPLAIN" | "USE" => "UTILITY",
        _ => "DML",
    }
}

/// A value as Athena writes it in a result.
fn shown(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => "null".into(),
        Value::Array(a) => format!("[{}]", a.iter().map(shown).collect::<Vec<_>>().join(", ")),
        Value::Object(o) => format!(
            "{{{}}}",
            o.iter()
                .map(|(k, v)| format!("{k}={}", shown(v)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        other => other.to_string(),
    }
}

fn column(c: &Value) -> Value {
    let full = c["type"].as_str().unwrap_or("varchar");
    let (base, args) = match full.split_once('(') {
        Some((b, rest)) => (b, rest.split(')').next().unwrap_or_default()),
        None => (full, ""),
    };
    let mut numbers = args.split(',').filter_map(|n| n.trim().parse::<u64>().ok());
    let (precision, scale) = (numbers.next(), numbers.next());
    json!({
        "CatalogName": "hive", "SchemaName": "", "TableName": "",
        "Name": c["name"], "Label": c["name"], "Type": base.trim(),
        "Precision": precision.unwrap_or(0), "Scale": scale.unwrap_or(0),
        "Nullable": "UNKNOWN", "CaseSensitive": base == "varchar" || base == "char",
    })
}

fn csv(columns: &[Value], rows: &[Vec<Value>]) -> String {
    let quote = |s: &str| format!("\"{}\"", s.replace('"', "\"\""));
    let mut out = columns
        .iter()
        .map(|c| quote(c["Name"].as_str().unwrap_or_default()))
        .collect::<Vec<_>>()
        .join(",");
    out.push('\n');
    for row in rows {
        let line: Vec<String> = row
            .iter()
            .map(|v| match v {
                Value::Null => String::new(),
                v => quote(&shown(v)),
            })
            .collect();
        out.push_str(&line.join(","));
        out.push('\n');
    }
    out
}

fn request(method: &str, path: &str, headers: Vec<(String, String)>, body: &str) -> OpInput {
    OpInput {
        method: method.into(),
        path: path.into(),
        query: Vec::new(),
        path_params: Vec::new(),
        headers,
        body: Value::Null,
        raw: Bytes::copy_from_slice(body.as_bytes()),
    }
}

fn parsed(output: &OpOutput) -> Option<Value> {
    match &output.body {
        mcle_sdk::Body::Bytes { data, .. } => serde_json::from_slice(data).ok(),
        _ => None,
    }
}

impl Queries {
    pub fn new(host: &Host, records: Store<Value>) -> Arc<Queries> {
        Arc::new(Queries {
            host: host.clone(),
            records,
            engines: Mutex::default(),
            active: Mutex::default(),
            changes: Mutex::default(),
        })
    }

    fn now(&self) -> f64 {
        (self.host.clock.now().unix_timestamp_nanos() / 1_000_000) as f64 / 1000.0
    }

    /// Credentials that give Trino what the caller may do, and no more.
    fn credentials(&self, ctx: &RequestContext, account: &str) -> (String, String) {
        let caller = ctx
            .principal
            .access_key
            .as_deref()
            .and_then(|k| sessions::lookup(&self.host, k));
        let arn = caller
            .as_ref()
            .map_or_else(|| ctx.principal.id.clone(), |s| s.arn.clone());
        let user = caller
            .as_ref()
            .map_or_else(|| ctx.principal.id.clone(), |s| s.user_id.clone());
        let mut s = sessions::mint(&self.host, account, &arn, &user, CREDENTIALS_SECONDS);
        if let Some(c) = caller {
            s.policy = c.policy;
            s.policy_arns = c.policy_arns;
            s.tags = c.tags;
            s.parent = c.parent;
            s.role_arn = c.role_arn;
            s.mfa_at = c.mfa_at;
        }
        s.sandbox = Some(ctx.sandbox.0.clone());
        sessions::save(&self.host, &s);
        (s.access_key_id, s.secret_access_key)
    }

    /// The Trino that queries of this caller run on, started if there is none.
    async fn engine(&self, ctx: &RequestContext) -> Result<String, String> {
        static NOTICE: Once = Once::new();
        NOTICE.call_once(|| {
            tracing::warn!("Athena queries run on Trino, which only approximates Athena");
        });
        let (account, region) = location(ctx);
        let caller = ctx
            .principal
            .access_key
            .as_deref()
            .unwrap_or(&ctx.principal.id);
        let key = format!(
            "athena/{account}/{region}/{}",
            mcle_cloud_aws::md5::hex(caller.as_bytes())
        );
        let compute = Compute::of(&self.host);
        let mut gone = Vec::new();
        let found = {
            let mut engines = locked(&self.engines);
            let now = self.now();
            engines.retain(|e| {
                let keep =
                    now - e.started < ENGINE_SECONDS && compute.status(&e.sb, &e.key).is_some();
                if !keep {
                    gone.push((e.sb.clone(), e.key.clone()));
                }
                keep
            });
            let found = engines.iter().any(|e| e.sb == ctx.sandbox && e.key == key);
            while !found && engines.len() >= MAX_ENGINES {
                let old = engines.remove(0);
                gone.push((old.sb, old.key));
            }
            found
        };
        for (sb, key) in gone {
            compute.delete(&sb, &key).await;
        }
        if found {
            return Ok(key);
        }
        let staged = Staged::new()?;
        staged.write("catalog", "awsdatacatalog.properties", CATALOG.as_bytes())?;
        let (access, secret) = self.credentials(ctx, &account);
        let env: BTreeMap<String, String> = [
            ("AWS_REGION", region),
            ("AWS_ENDPOINT_URL", self.host.config().public_base_url),
            ("AWS_ACCESS_KEY_ID", access),
            ("AWS_SECRET_ACCESS_KEY", secret),
            ("PORT", PORT.to_string()),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
        let image = std::env::var("MCLE_TRINO_IMAGE")
            .ok()
            .filter(|i| !i.is_empty())
            .unwrap_or_else(|| DEFAULT_IMAGE.into());
        let mut trino = app::container(
            "trino",
            ImageRef {
                reference: image,
                auth: None,
            },
            Vec::new(),
            Vec::new(),
            env,
            app::limits(4 << 30, 0.0),
        );
        trino.mounts = vec![staged.mount("catalog", CATALOG_DIR, true)?];
        let spec = WorkloadSpec {
            containers: vec![trino],
            replicas: 1,
            ingress_port: Some(PORT),
            restart: Restart::Always,
            ..Default::default()
        };
        compute
            .apply(&ctx.sandbox, &key, spec)
            .await
            .map_err(|e| e.message)?;
        locked(&self.engines).push(Engine {
            key: key.clone(),
            sb: ctx.sandbox.clone(),
            started: self.now(),
            _files: staged,
        });
        Ok(key)
    }

    fn execution(&self, ctx: &RequestContext, id: &str) -> Result<Value, CloudError> {
        let (account, region) = location(ctx);
        let key = record_key(&account, &region, id);
        let mut record = self
            .records
            .get(&ctx.sandbox, &key)
            .ok_or_else(|| invalid(format!("QueryExecution {id} was not found.")))?;
        let state = text(&record["execution"]["Status"], "State").to_string();
        if ["QUEUED", "RUNNING"].contains(&state.as_str()) && !locked(&self.active).contains(id) {
            // MCLE restarted while it ran.
            self.finish(&mut record, "FAILED", "The query was lost.");
            let _ = self.records.put(&ctx.sandbox, &key, &record);
        }
        Ok(record)
    }

    fn finish(&self, record: &mut Value, state: &str, reason: &str) {
        let now = self.now();
        let status = &mut record["execution"]["Status"];
        status["State"] = json!(state);
        status["CompletionDateTime"] = json!(now);
        if !reason.is_empty() {
            status["StateChangeReason"] = json!(reason);
        }
        if state == "FAILED" {
            status["AthenaError"] = json!({"ErrorCategory": 2, "ErrorType": 1,
                "Retryable": false, "ErrorMessage": reason});
        }
    }

    /// Applies `change` to a query's record unless it has already ended.
    fn update(&self, run: &Run, change: impl FnOnce(&mut Value)) -> bool {
        let _guard = locked(&self.changes);
        let Some(mut record) = self.records.get(&run.sb, &run.record) else {
            return false;
        };
        let state = text(&record["execution"]["Status"], "State");
        if !["QUEUED", "RUNNING"].contains(&state) {
            return false;
        }
        change(&mut record);
        self.records.put(&run.sb, &run.record, &record).is_ok()
    }

    fn live(&self, run: &Run) -> bool {
        self.update(run, |_| {})
    }

    pub async fn start(
        self: &Arc<Self>,
        ctx: &RequestContext,
        body: &Value,
        workgroup: &Value,
    ) -> Result<Value, CloudError> {
        if !Compute::of(&self.host).available() {
            return Err(invalid(
                "MCLE_ATHENA_QUERIES=trino also needs --sidecars <docker|podman>.",
            ));
        }
        let sql = text(body, "QueryString");
        if sql.trim().is_empty() || sql.len() > 262_144 {
            return Err(invalid("QueryString takes 1 to 262144 characters."));
        }
        for member in ["ExecutionParameters", "EngineConfiguration"] {
            if !body[member].is_null() {
                return Err(invalid(format!("MCLE does not apply {member}.")));
            }
        }
        if body["ResultReuseConfiguration"]["ResultReuseByAgeConfiguration"]["Enabled"] == true {
            return Err(invalid("MCLE does not reuse query results."));
        }
        let name = text(workgroup, "Name");
        if workgroup["State"] == "DISABLED" {
            return Err(invalid(format!("WorkGroup {name} is disabled.")));
        }
        let context = &body["QueryExecutionContext"];
        let catalog = context["Catalog"].as_str().unwrap_or("AwsDataCatalog");
        if !catalog.eq_ignore_ascii_case("AwsDataCatalog") {
            return Err(invalid("MCLE queries the AwsDataCatalog only."));
        }
        let database = context["Database"].as_str().unwrap_or("default");
        if database.chars().any(char::is_control) {
            return Err(invalid("Database is not valid."));
        }
        let config = &workgroup["Configuration"];
        let mine = &body["ResultConfiguration"];
        let enforced = config["EnforceWorkGroupConfiguration"] == true;
        let location_of = |c: &Value| c["OutputLocation"].as_str().map(str::to_string);
        let set = location_of(&config["ResultConfiguration"]);
        let output = match enforced {
            true => set.or_else(|| location_of(mine)),
            false => location_of(mine).or(set),
        }
        .ok_or_else(|| invalid("No output location provided."))?;
        let rest = output
            .strip_prefix("s3://")
            .ok_or_else(|| invalid("OutputLocation must be an s3:// location."))?;
        let (bucket, prefix) = rest.split_once('/').unwrap_or((rest, ""));

        let (account, region) = location(ctx);
        let token = body["ClientRequestToken"].as_str();
        let repeated = self
            .records
            .list(&ctx.sandbox, &record_key(&account, &region, ""))
            .into_iter()
            .map(|(_, r)| r)
            .find(|r| token.is_some() && r["token"].as_str() == token);
        if let Some(found) = repeated {
            let e = &found["execution"];
            if e["Query"] != sql || e["WorkGroup"] != name {
                return Err(invalid(
                    "ClientRequestToken was used for a different request.",
                ));
            }
            return Ok(json!({ "QueryExecutionId": e["QueryExecutionId"] }));
        }
        let engine = self
            .engine(ctx)
            .await
            .map_err(|why| CloudError::internal(format!("Trino could not be started: {why}")))?;
        let id = self.host.ids.uuid().to_string();
        let kind = statement_type(sql);
        let prefix = prefix.trim_end_matches('/');
        let extension = if kind == "DML" { "csv" } else { "txt" };
        let object = match prefix {
            "" => format!("{id}.{extension}"),
            p => format!("{p}/{id}.{extension}"),
        };
        let record = json!({"token": token, "execution": {
            "QueryExecutionId": id, "Query": sql, "StatementType": kind, "WorkGroup": name,
            "ResultConfiguration": {"OutputLocation": format!("s3://{bucket}/{object}")},
            "QueryExecutionContext": {"Catalog": "AwsDataCatalog", "Database": database},
            "EngineVersion": config["EngineVersion"],
            "Status": {"State": "QUEUED", "SubmissionDateTime": self.now()},
            "Statistics": {"DataScannedInBytes": 0},
        }});
        let key = record_key(&account, &region, &id);
        self.records.put(&ctx.sandbox, &key, &record)?;
        locked(&self.active).insert(id.clone());
        let arn = format!("arn:aws:athena:{region}:{account}:workgroup/{name}");
        let run = Run {
            sb: ctx.sandbox.clone(),
            record: key,
            id: id.clone(),
            engine,
            sql: sql.to_string(),
            database: database.to_string(),
            identity: Identity {
                sandbox: ctx.sandbox.clone(),
                account,
                region,
                principal: ctx.principal.clone(),
                origin: arn,
            },
            output: (bucket.to_string(), object),
            cutoff: config["BytesScannedCutoffPerQuery"].as_u64(),
        };
        let this = self.clone();
        tokio::spawn(async move { this.run(run).await });
        Ok(json!({ "QueryExecutionId": id }))
    }

    async fn run(&self, run: Run) {
        let began = Instant::now();
        let answer = self.ask(&run).await;
        let written = match &answer {
            Ok(Some(a)) => {
                let columns: Vec<Value> = a.columns.iter().map(column).collect();
                let (bucket, key) = &run.output;
                let data = match columns.is_empty() {
                    true => String::new(),
                    false => csv(&columns, &a.rows),
                };
                workload::put_object(&self.host, &run.identity, bucket, key, data.into())
                    .await
                    .map_err(|e| format!("The results cannot be written: {}", e.message))
            }
            _ => Ok(()),
        };
        let total = began.elapsed().as_millis() as u64;
        self.update(&run, |record| {
            let failed = match (answer, written) {
                (Err(why), _) | (_, Err(why)) => Some(why),
                (Ok(None), _) => return,
                (Ok(Some(a)), Ok(())) => {
                    record["execution"]["Statistics"] = json!({
                        "DataScannedInBytes": a.scanned,
                        "EngineExecutionTimeInMillis": total,
                        "TotalExecutionTimeInMillis": total,
                    });
                    record["columns"] = json!(a.columns.iter().map(column).collect::<Vec<_>>());
                    record["rows"] = json!(a.rows);
                    record["updated"] = json!(a.updated);
                    None
                }
            };
            match failed {
                Some(why) => self.finish(record, "FAILED", &why),
                None => self.finish(record, "SUCCEEDED", ""),
            }
        });
        locked(&self.active).remove(&run.id);
    }

    /// Runs the statement on Trino; `None` when the query was stopped meanwhile.
    async fn ask(&self, run: &Run) -> Result<Option<Answer>, String> {
        let compute = Compute::of(&self.host);
        let to = compute
            .upstream(&run.sb, &run.engine, Some(PORT), STARTUP)
            .await
            .ok_or("Trino did not start")?;
        let headers = vec![
            ("host".to_string(), to.to_string()),
            ("x-trino-user".to_string(), "mcle".to_string()),
            ("x-trino-catalog".to_string(), "awsdatacatalog".to_string()),
            ("x-trino-schema".to_string(), run.database.clone()),
        ];
        let began = Instant::now();
        let mut answer = Answer::default();
        let mut next: Option<String> = None;
        loop {
            if !self.live(run) {
                if let Some(path) = &next {
                    let cancel = request("DELETE", path, headers.clone(), "");
                    ingress::forward(to, &cancel, path, REQUEST).await;
                }
                return Ok(None);
            }
            let (method, path, sql) = match &next {
                Some(path) => ("GET", path.clone(), ""),
                None => ("POST", "/v1/statement".to_string(), run.sql.as_str()),
            };
            let call = request(method, &path, headers.clone(), sql);
            let output = ingress::forward(to, &call, &path, REQUEST).await;
            let starting = began.elapsed() < STARTUP;
            if output.status != 200 {
                // Not listening yet, or busy.
                if [429, 502, 503, 504].contains(&output.status) && starting {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    continue;
                }
                return Err(format!("Trino answered {}", output.status));
            }
            let found = parsed(&output).ok_or("Trino's answer is not JSON")?;
            if let Some(error) = found.get("error") {
                if error["errorName"] == "SERVER_STARTING_UP" && starting {
                    next = None;
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    continue;
                }
                return Err(text(error, "message").to_string());
            }
            self.update(run, |r| {
                r["execution"]["Status"]["State"] = json!("RUNNING")
            });
            if let Some(columns) = found["columns"].as_array() {
                answer.columns.clone_from(columns);
            }
            for row in found["data"].as_array().into_iter().flatten() {
                answer
                    .rows
                    .push(row.as_array().cloned().unwrap_or_default());
            }
            if answer.rows.len() > MAX_ROWS {
                return Err(format!("MCLE keeps at most {MAX_ROWS} result rows."));
            }
            answer.scanned = found["stats"]["processedBytes"]
                .as_u64()
                .unwrap_or_default();
            answer.updated = found["updateCount"].as_u64().or(answer.updated);
            next = found["nextUri"].as_str().and_then(|uri| {
                let rest = uri.split_once("://").map_or(uri, |(_, r)| r);
                rest.find('/')
                    .and_then(|at| rest.get(at..))
                    .map(str::to_string)
            });
            if run.cutoff.is_some_and(|c| answer.scanned > c) {
                return Err("Bytes scanned limit was exceeded".into());
            }
            if next.is_none() {
                if !found["stats"].is_object() {
                    return Err("The answer is not Trino's: it has no statistics.".into());
                }
                return Ok(Some(answer));
            }
        }
    }

    pub fn get(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let record = self.execution(ctx, text(body, "QueryExecutionId"))?;
        Ok(json!({"QueryExecution": record["execution"]}))
    }

    pub fn batch_get(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let ids = body["QueryExecutionIds"]
            .as_array()
            .filter(|ids| (1..=50).contains(&ids.len()))
            .ok_or_else(|| invalid("QueryExecutionIds takes 1 to 50 ids."))?;
        let (mut found, mut missing) = (Vec::new(), Vec::new());
        for id in ids.iter().filter_map(Value::as_str) {
            match self.execution(ctx, id) {
                Ok(r) => found.push(r["execution"].clone()),
                Err(e) => missing.push(json!({"QueryExecutionId": id,
                    "ErrorCode": e.code, "ErrorMessage": e.message})),
            }
        }
        Ok(json!({"QueryExecutions": found, "UnprocessedQueryExecutionIds": missing}))
    }

    pub fn list(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let (account, region) = location(ctx);
        let workgroup = body["WorkGroup"].as_str().unwrap_or(crate::PRIMARY);
        let mut found: Vec<Value> = self
            .records
            .list(&ctx.sandbox, &record_key(&account, &region, ""))
            .into_iter()
            .map(|(_, r)| r["execution"].clone())
            .filter(|e| e["WorkGroup"] == workgroup)
            .collect();
        found.sort_by(|a, b| {
            let at = |e: &Value| e["Status"]["SubmissionDateTime"].as_f64().unwrap_or(0.0);
            at(b).total_cmp(&at(a))
        });
        let ids = found
            .into_iter()
            .map(|e| e["QueryExecutionId"].clone())
            .collect();
        page(body, "QueryExecutionIds", ids)
    }

    pub fn stop(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let id = text(body, "QueryExecutionId");
        let _guard = locked(&self.changes);
        let mut record = self.execution(ctx, id)?;
        let state = text(&record["execution"]["Status"], "State");
        if ["QUEUED", "RUNNING"].contains(&state) {
            self.finish(&mut record, "CANCELLED", "Query was cancelled by the user.");
            let (account, region) = location(ctx);
            let key = record_key(&account, &region, id);
            self.records.put(&ctx.sandbox, &key, &record)?;
        }
        Ok(json!({}))
    }

    pub fn results(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let record = self.execution(ctx, text(body, "QueryExecutionId"))?;
        let execution = &record["execution"];
        let state = text(&execution["Status"], "State");
        if state != "SUCCEEDED" {
            return Err(invalid(format!(
                "Query has not yet finished. Current state: {state}"
            )));
        }
        let columns = record["columns"].as_array().cloned().unwrap_or_default();
        let mut rows: Vec<Value> = Vec::new();
        // The first row of a query's results holds the column names.
        if execution["StatementType"] == "DML" && !columns.is_empty() {
            let names: Vec<Value> = columns
                .iter()
                .map(|c| json!({"VarCharValue": c["Name"]}))
                .collect();
            rows.push(json!({ "Data": names }));
        }
        for row in record["rows"].as_array().into_iter().flatten() {
            let data: Vec<Value> = row
                .as_array()
                .into_iter()
                .flatten()
                .map(|v| match v {
                    Value::Null => json!({}),
                    v => json!({"VarCharValue": shown(v)}),
                })
                .collect();
            rows.push(json!({ "Data": data }));
        }
        let start = match body["NextToken"].as_str() {
            None | Some("") => 0,
            Some(t) => t
                .parse::<usize>()
                .map_err(|_| invalid("NextToken is not valid."))?,
        };
        let size = body["MaxResults"]
            .as_u64()
            .map_or(1000, |n| (n as usize).clamp(1, 1000));
        let end = rows.len().min(start.saturating_add(size));
        let mut out = json!({
            "UpdateCount": record["updated"].as_u64().unwrap_or(0),
            "ResultSet": {
                "Rows": rows.get(start..end).unwrap_or_default(),
                "ResultSetMetadata": {"ColumnInfo": columns},
            },
        });
        if end < rows.len() {
            out["NextToken"] = json!(end.to_string());
        }
        Ok(out)
    }
}
