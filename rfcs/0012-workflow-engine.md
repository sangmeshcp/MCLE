# RFC 0012: Workflow engine and internal calls (W2.4)

- Status: accepted and implemented, except JSONata (migration step 5); see "As implemented"
- Author: Sangamesh patil
- Affects: new `engines/workflow`; `mcle-sdk` (`Invoker`, `Host`), `mcle-core` (host wiring,
  `CoverageEntry`), `mcle-gateway` (pipeline split); new `services/aws/sfn`,
  `services/gcp/{workflows,workflowexecutions}`. RFC 0013 depends on the `Invoker` here; RFCs
  0011 and 0014 may use it.

## Motivation

Step Functions and GCP Workflows are absent. A workflow is only useful if its tasks really call
queues, tables and functions, and those calls must be checked like any client call. Today a
facade can reach another only through `pubsub::relay` (anonymous principal, no IAM, no coverage
entry, no result) or `Functions::invoke_target` (functions only).

## Design

### Internal calls (`mcle-sdk`)

```rust
pub enum CallTarget {
    /// A named operation; the caller supplies `path_params` and a parsed body.
    Op { service: String, op: String, path_params: Vec<(String, String)> },
    /// Routed like a client request (ARM paths, Google REST paths).
    Rest { method: String, path: String },
}

pub struct InternalCall {
    pub cloud: CloudId,
    pub target: CallTarget,
    pub sandbox: SandboxId,
    pub principal: Principal,      // the execution role or service account
    pub scope: Scope,
    pub query: Vec<(String, String)>,
    pub headers: Vec<(String, String)>,
    pub body: Value,
    pub raw: Bytes,
    pub origin: ResourceId,        // execution or stack that caused the call
    pub depth: u8,
}

#[async_trait::async_trait]
pub trait Invoker: Send + Sync {
    /// `Err` is the same `CloudError` a client would have been sent.
    async fn call(&self, call: InternalCall) -> Result<OpOutput, CloudError>;
}
// Host gains: pub invoker: Arc<std::sync::OnceLock<Arc<dyn Invoker>>>
```

The gateway implements `Invoker` and fills the slot at start. `pipeline::handle` is split so
that both paths run one function, `execute(ctx, meta, service, op, input)`: IAM
(`IamEngine::authorize`), faults (`FaultSet::check`), `PipelineLayer`s, `ServiceFacade::dispatch`
and `CoverageRecorder::record`. Internal calls skip only detection, parsing, authentication and
rendering. So IAM modes, `--strict`, the report, faults and sandboxes apply unchanged.
`CoverageEntry` gains `via: Option<String>` (the origin). The gateway still names no cloud.

`OpInput.body` must have the shape the facade receives from a client. Each integration has a
test that proves it. `depth` is passed to the callee as an internal header `x-mcle-depth`,
stripped from client requests like `x-mcle-pinned-service`; calls with `depth > 16` fail.

As implemented:

- The split is `pipeline::invoke`; the gateway fills the slot when it is built, not at start,
  and holds itself weakly in it. `/_mcle/requests` entries carry `via` too.
- A `Rest` call's scope is derived from its path by the adapter, as for a client. Taking it from
  the caller would let a path and the scope IAM sees disagree. `InternalCall::scope` applies to
  `Op` calls.
- An `Op` call gets the method, path and query of the op's first REST route, or `POST /`.
  `raw` defaults to `body` as JSON.
- A call to a service or op that is not installed is recorded as L0, like a client's.

### Engine

`engines/workflow` runs a neutral graph. It does not parse ASL or GCP YAML.

```rust
pub struct Definition { pub start: NodeId, pub nodes: BTreeMap<NodeId, Node> }

pub enum Node {
    Task { task: Value, input: Expr, output: Expr, retry: Vec<Retry>, catch: Vec<Catch>,
           timeout: Option<Expr>, heartbeat: Option<Expr>, next: Option<NodeId> },
    Choice { branches: Vec<(Expr, NodeId)>, default: Option<NodeId> },
    Wait { until: WaitSpec, next: Option<NodeId> },
    Assign { output: Expr, next: Option<NodeId> },
    Parallel { branches: Vec<Definition>, /* retry, catch, next */ },
    Map { items: Expr, body: Box<Definition>, max_concurrency: u32, /* ... */ },
    Succeed,
    Fail { error: Expr, cause: Expr },
}

/// Implemented by the facade that parsed the definition (JSONPath, JSONata, GCP expressions).
pub trait Expressions: Send + Sync {
    fn eval(&self, expr: &Expr, vars: &Value) -> Result<Value, WorkflowError>;
}

pub enum TaskPoll {
    Done(Result<Value, WorkflowError>),
    Again { after: time::Duration, state: Value }, // `.sync` polling
    AwaitCallback,                                 // completed by token
}

#[async_trait::async_trait]
pub trait TaskRunner: Send + Sync {
    async fn start(&self, x: &Execution, task: &Value, input: Value, token: &str) -> TaskPoll;
    async fn poll(&self, x: &Execution, task: &Value, state: Value) -> TaskPoll;
}

impl WorkflowEngine {
    pub fn new(host: &Host) -> Self;
    pub fn register(&self, dialect: &'static str, e: Arc<dyn Expressions>, r: Arc<dyn TaskRunner>);
    pub fn start(&self, sb: &SandboxId, req: StartRequest) -> Result<Execution, WorkflowError>;
    pub async fn run_sync(&self, sb: &SandboxId, req: StartRequest) -> Result<Execution, WorkflowError>;
    pub fn stop(&self, sb: &SandboxId, id: &str, cause: Value) -> Result<(), WorkflowError>;
    pub fn complete(&self, sb: &SandboxId, token: &str, r: Result<Value, WorkflowError>)
        -> Result<(), WorkflowError>;
    pub fn history(&self, sb: &SandboxId, id: &str) -> Vec<HistoryEvent>;
}
```

`task` is opaque to the engine. The Step Functions runner maps resource ARNs
(`arn:aws:states:::sqs:sendMessage[.sync|.waitForTaskToken]`, `lambda:invoke`,
`aws-sdk:<service>:<action>`) to `InternalCall`s. An ARN with no mapping is rejected at
`CreateStateMachine` with `InvalidDefinition`, not at run time and never skipped. The GCP runner
maps `http.*` calls to `googleapis.com` hosts onto `CallTarget::Rest`, and rejects other hosts
unless they are loopback.

Parsers live in the facades (`services/aws/sfn/src/asl.rs`), so a definition error uses the
vendor's wording and a new dialect needs no engine change.

As implemented (the sketch above is replaced by `engines/workflow`):

- There is no `register()`: each facade owns a `WorkflowEngine::new(host, name, dialect, runner,
  limits)`, with its own state namespaces.
- A `Program` is a list of blocks of named steps. Besides the nodes above it has `Call`
  (subworkflow with its own variables), `Try` (a block with handlers, sharing variables) and
  `Return`. `Parallel` and `Map` may name variables their branches share.
- `Dialect` has `eval`, `apply` (which may change variables), `matches` (error predicates),
  `limit_error` and `timeout_error`, so error names are the vendor's.
- `TaskPoll::Await { submitted }` carries what the request that handed out the token returned.
- Activities are claimed from the engine (`WorkflowEngine::claim`), not `engines/queue`.
- History is also capped by size. A facade may turn recording off (Express, Google).
- The role is not checked for existence; an existing role whose trust policy does not name
  Step Functions is refused.

### Time, IDs and scheduling

Deadlines (`Wait`, retry backoff, timeouts, heartbeats, `.sync` polls) are stored as absolute
`Host::clock` times. One scheduler task per process, started on first use, wakes every few
milliseconds of real time and runs what is due. With `--clock fixed:...`,
`POST /_mcle/clock/advance` releases waits at once. With the real clock, `advance` does nothing
today, so waits take real time.

Execution ARNs use the client's name or `Host::ids`. Task tokens, event IDs and branch IDs are
`SHA-256(execution id, event sequence, branch path)`, so concurrent branches do not depend on
scheduling order. Seeded runs are reproducible when definitions have no concurrency; with it,
history order between branches may differ.

### Persistence

Executions (frames, variables, deadlines, attempt counts), history and an index of sandboxes
with live timers are `StateStore` namespaces `workflow-*`, so snapshots include them. A
transition is stored before its side effect starts. After an import or restart, a task that was
in flight runs again: at-least-once, documented. The scheduler rebuilds from the index.

### Security

- No egress: tasks reach only MCLE operations, local functions and loopback.
- The role is stored at start and used as the principal for every task. Under `enforce`, a
  missing permission fails the task with the vendor's error. Creation checks that the role
  trusts the service `[VERIFY evaluator support]`.
- Limits (AWS values `[VERIFY]`): state payload 256 KiB, history 25,000 events, definition
  1 MiB, `Map`/`Parallel` concurrency capped at 40, 100 live executions per sandbox, nesting
  `depth` 16. A loop with no `Wait` yields after each step and ends at the history limit.
- `reset` cancels tasks and drops timers for the sandbox.

## Testing

No Docker or egress. Engine unit tests with a fake `TaskRunner` and `ManualClock`. SDK tests
with boto3 `stepfunctions` and `google-cloud-workflows` (REST transport). Functions use process
mode. IAM allow and deny under `--iam enforce`. Terraform: `aws_sfn_state_machine`,
`google_workflows_workflow`. Cross-service: `sqs:sendMessage.waitForTaskToken`, a consumer calls
`SendTaskSuccess`.

## Alternatives

- **Loopback HTTP from the engine to the gateway:** needs a signer per cloud inside facades and
  credentials for roles.
- **Direct calls to other engines:** duplicates facade semantics and bypasses IAM and coverage.
- **Separate interpreters per cloud:** duplicates retry, timer and persistence logic.
- **AWS Step Functions Local as a sidecar:** needs Java or Docker, AWS only.

## Migration

1. `Invoker` and the pipeline split. *Accept:* an internal call is denied under `enforce`,
   hit by a fault rule, listed in the report with `via`, and isolated by sandbox; no change in
   existing tests.
2. Engine: Task, Choice, Wait, Assign, Succeed, Fail, Retry/Catch. *Accept:* advancing the
   clock finishes a one-hour wait; export, restart and import resume it.
3. Step Functions with JSONPath and Lambda, SQS, SNS, DynamoDB tasks. *Accept:* boto3 tests and
   `aws_sfn_state_machine` apply and destroy.
4. Parallel, Map, `.sync`, callback tokens, Express `StartSyncExecution`.
5. JSONata (see question 1). *Not done:* no crate is approved; it is refused at creation.
6. GCP Workflows and Executions. *Accept:* a workflow publishes to Pub/Sub under `enforce`.

## Open questions

1. **JSONPath and JSONata need code or crates outside DESIGN §20.** *Recommend* writing the ASL
   JSONPath subset and intrinsic functions in the facade; ask for approval of a JSONata crate
   (licence and fidelity `[VERIFY]`) before PR 5, and reject `QueryLanguage: JSONata` until then.
2. **GCP Workflows source is YAML or JSON; no YAML crate is approved.** *Recommend* one YAML
   dependency, shared with RFC 0013, approved once. JSON sources work without it.
3. **Should real-clock waits be shortened?** *Recommend* no hidden scaling; document
   `--clock fixed` plus `advance`.
4. **Activities** (`GetActivityTask` long poll)? *Recommend* after PR 4, on `engines/queue`.
