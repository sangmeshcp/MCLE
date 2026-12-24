//! `google.spanner.v1.Spanner`: each call is forwarded to the emulator under the name the
//! database has there. REST calls take the same path, as the request message they describe.

use crate::{gen, invalid, Spanner};
use mcle_cloud_gcp::emulator::not_found;
use mcle_engine_upstream::rename;
use mcle_sdk::{
    CallTarget, CloudError, CloudId, InternalCall, MessageSink, MessageSource, OpId, OpInput,
    OpOutput, RequestContext, ResourceId, StreamOp,
};
use serde_json::{json, Value};

pub(crate) const PREFIX: &str = "projects.instances.databases.sessions.";
const SERVICE: &str = "google.spanner.v1.Spanner";
/// Messages of one streaming call that a REST response may hold.
const REST_MESSAGES: usize = 10_000;

macro_rules! calls {
    ($($method:literal, $call:literal => $op:ident),+ $(,)?) => {
        pub(crate) static STREAMS: &[StreamOp] = &[$(StreamOp {
            method: concat!("google.spanner.v1.Spanner/", $method),
            op: gen::op::$op,
        }),+];
        /// The method each REST operation is.
        const METHODS: &[(&str, &str)] = &[$(($call, $method)),+];
    };
}

calls!(
    "CreateSession", "create" => PROJECTS_INSTANCES_DATABASES_SESSIONS_CREATE,
    "BatchCreateSessions", "batchCreate" => PROJECTS_INSTANCES_DATABASES_SESSIONS_BATCH_CREATE,
    "GetSession", "get" => PROJECTS_INSTANCES_DATABASES_SESSIONS_GET,
    "ListSessions", "list" => PROJECTS_INSTANCES_DATABASES_SESSIONS_LIST,
    "DeleteSession", "delete" => PROJECTS_INSTANCES_DATABASES_SESSIONS_DELETE,
    "ExecuteSql", "executeSql" => PROJECTS_INSTANCES_DATABASES_SESSIONS_EXECUTE_SQL,
    "ExecuteStreamingSql", "executeStreamingSql" => PROJECTS_INSTANCES_DATABASES_SESSIONS_EXECUTE_STREAMING_SQL,
    "ExecuteBatchDml", "executeBatchDml" => PROJECTS_INSTANCES_DATABASES_SESSIONS_EXECUTE_BATCH_DML,
    "Read", "read" => PROJECTS_INSTANCES_DATABASES_SESSIONS_READ,
    "StreamingRead", "streamingRead" => PROJECTS_INSTANCES_DATABASES_SESSIONS_STREAMING_READ,
    "BeginTransaction", "beginTransaction" => PROJECTS_INSTANCES_DATABASES_SESSIONS_BEGIN_TRANSACTION,
    "Commit", "commit" => PROJECTS_INSTANCES_DATABASES_SESSIONS_COMMIT,
    "Rollback", "rollback" => PROJECTS_INSTANCES_DATABASES_SESSIONS_ROLLBACK,
    "PartitionQuery", "partitionQuery" => PROJECTS_INSTANCES_DATABASES_SESSIONS_PARTITION_QUERY,
    "PartitionRead", "partitionRead" => PROJECTS_INSTANCES_DATABASES_SESSIONS_PARTITION_READ,
    "BatchWrite", "batchWrite" => PROJECTS_INSTANCES_DATABASES_SESSIONS_BATCH_WRITE,
);

/// The database a request is about, read from the field that names it.
fn database_of(request: &Value) -> Result<String, CloudError> {
    let named = ["session", "database", "name"]
        .iter()
        .find_map(|k| request[*k].as_str().filter(|v| !v.is_empty()))
        .unwrap_or_default();
    let database = named.split_once("/sessions/").map_or(named, |(d, _)| d);
    let parts: Vec<&str> = database.split('/').collect();
    match parts.as_slice() {
        ["projects", _, "instances", _, "databases", _] => Ok(database.to_string()),
        _ => Err(invalid(format!("Invalid resource name {named:?}."))),
    }
}

/// The session names a response carries, under the client's names.
fn answered(reply: &mut Value, engine: &str, database: &str) {
    if let Some(name) = reply.get_mut("name") {
        rename(name, engine, database);
    }
    for list in ["session", "sessions"] {
        if let Some(sessions) = reply.get_mut(list).and_then(Value::as_array_mut) {
            for s in sessions {
                if let Some(name) = s.get_mut("name") {
                    rename(name, engine, database);
                }
            }
        }
    }
}

/// Receives each message of a reply.
#[async_trait::async_trait]
trait Take: Send {
    async fn take(&mut self, message: Value) -> Result<(), CloudError>;
}

struct ToSink<'a>(&'a mut dyn MessageSink);

#[async_trait::async_trait]
impl Take for ToSink<'_> {
    async fn take(&mut self, message: Value) -> Result<(), CloudError> {
        self.0.send(message).await
    }
}

#[async_trait::async_trait]
impl Take for Vec<Value> {
    async fn take(&mut self, message: Value) -> Result<(), CloudError> {
        if self.len() == REST_MESSAGES {
            return Err(invalid("The result is too large for one REST response."));
        }
        self.push(message);
        Ok(())
    }
}

impl Spanner {
    /// A transaction that writes needs more than the call that begins it.
    async fn check_transaction(
        &self,
        ctx: &RequestContext,
        method: &str,
        request: &Value,
    ) -> Result<(), CloudError> {
        let options = match method {
            "BeginTransaction" => vec![&request["options"]],
            "ExecuteSql" | "ExecuteStreamingSql" | "Read" | "StreamingRead" | "ExecuteBatchDml" => {
                vec![
                    &request["transaction"]["begin"],
                    &request["transaction"]["singleUse"],
                ]
            }
            _ => return Ok(()),
        };
        for (field, op) in [
            ("readWrite", "beginReadWrite"),
            ("partitionedDml", "beginPartitionedDml"),
        ] {
            if !options.iter().any(|o| o[field].is_object()) {
                continue;
            }
            let session = request["session"].clone();
            let call = InternalCall {
                cloud: CloudId::GCP,
                target: CallTarget::Op {
                    service: "spanner".into(),
                    op: format!("{PREFIX}{op}"),
                    path_params: Vec::new(),
                },
                sandbox: ctx.sandbox.clone(),
                principal: ctx.principal.clone(),
                scope: ctx.scope.clone(),
                query: Vec::new(),
                headers: Vec::new(),
                body: json!({ "session": session }),
                raw: Default::default(),
                origin: ResourceId::GcpName {
                    service: Some("spanner.googleapis.com".into()),
                    path: session.as_str().unwrap_or_default().into(),
                },
                depth: 1,
            };
            self.host.invoker()?.call(call).await?;
        }
        Ok(())
    }

    /// Runs `method` on the emulator, giving `out` each message of the reply.
    async fn forward(
        &self,
        ctx: &RequestContext,
        method: &str,
        request: Value,
        out: &mut dyn Take,
    ) -> Result<(), CloudError> {
        self.check_transaction(ctx, method, &request).await?;
        if !self.active() {
            self.endpoint().await?;
        }
        let database = database_of(&request)?;
        let record =
            self.records
                .get(&ctx.sandbox, crate::admin::DATABASE, "Database", &database)?;
        let endpoint = self.endpoint().await?;
        let server = (endpoint.host.as_str(), endpoint.port);
        let full = format!("{SERVICE}/{method}");
        let opens = matches!(method, "CreateSession" | "BatchCreateSessions");
        for attempt in 0..2 {
            let engine = self.ensure_database(ctx, &endpoint, &record).await?;
            let mut forwarded = request.clone();
            for field in ["session", "database", "name"] {
                if let Some(v) = forwarded.get_mut(field) {
                    rename(v, &database, &engine);
                }
            }
            let mut sent = false;
            let result: Result<(), CloudError> = async {
                let mut replies = self.grpc()?.call(server, &full, forwarded).await?;
                while let Some(mut reply) = replies.next().await? {
                    answered(&mut reply, &engine, &database);
                    sent = true;
                    out.take(reply).await?;
                }
                Ok(())
            }
            .await;
            match result {
                Ok(()) => return Ok(()),
                // The emulator was restarted and lost the database: create it again, once.
                Err(e) if opens && e.code == "NOT_FOUND" && attempt == 0 && !sent => {
                    self.forget(&ctx.sandbox, &database);
                }
                Err(mut e) => {
                    e.message = e.message.replace(&engine, &database);
                    return Err(e);
                }
            }
        }
        Err(not_found("Database", &database))
    }

    pub(crate) async fn data_grpc(
        &self,
        ctx: &RequestContext,
        op: OpId,
        input: &mut dyn MessageSource,
        output: &mut dyn MessageSink,
    ) -> Result<(), CloudError> {
        let method = STREAMS
            .iter()
            .find(|s| s.op == op)
            .and_then(|s| s.method.rsplit('/').next())
            .ok_or_else(|| CloudError::not_implemented("spanner", &ctx.op))?;
        let Some(request) = input.recv().await else {
            return Err(invalid("missing request message"));
        };
        self.forward(ctx, method, request?, &mut ToSink(output))
            .await
    }

    pub(crate) async fn data_rest(
        &self,
        ctx: &RequestContext,
        call: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        // The checks of `check_transaction`, made as operations of their own.
        if matches!(call, "beginReadWrite" | "beginPartitionedDml") {
            return Ok(OpOutput::json(json!({})));
        }
        let method = METHODS
            .iter()
            .find(|(c, _)| *c == call)
            .map(|(_, m)| *m)
            .ok_or_else(|| CloudError::not_implemented("spanner", call))?;
        let mut request = match input.body.is_object() {
            true => input.body.clone(),
            false => json!({}),
        };
        match call {
            "create" | "batchCreate" | "list" => {
                request["database"] = json!(input.param("database").unwrap_or_default());
                for k in ["pageSize", "pageToken", "filter"] {
                    if let Some(v) = input.query(k) {
                        request[k] = match k {
                            "pageSize" => json!(v.parse::<i32>().unwrap_or_default()),
                            _ => json!(v),
                        };
                    }
                }
            }
            "get" | "delete" => {
                request["name"] = json!(input.param("session").unwrap_or_default());
            }
            _ => request["session"] = json!(input.param("session").unwrap_or_default()),
        }
        let mut replies: Vec<Value> = Vec::new();
        self.forward(ctx, method, request, &mut replies).await?;
        Ok(OpOutput::json(match call {
            "executeStreamingSql" | "streamingRead" | "batchWrite" => Value::Array(replies),
            _ => replies.pop().unwrap_or_else(|| json!({})),
        }))
    }
}
