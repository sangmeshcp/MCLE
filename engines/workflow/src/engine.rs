//! Executions, the scheduler and persistence.
//!
//! An execution is a tree of frames, one per concurrently running path. Every transition is
//! made under one lock, written to the state store, and only then are its side effects (task
//! calls) started, so an exported state resumes where it stopped. A task that was in flight runs
//! again: at-least-once.

use crate::model::{too_deep, Catch, Node, Program, Retry, Step, Vars, WorkflowError};
use crate::{Dialect, TaskPoll, TaskRunner};
use mcle_sdk::{Clock, Host, SandboxId, Store};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;
use tokio::task::AbortHandle;

/// Real time between scheduler passes.
const TICK: Duration = Duration::from_millis(10);
/// Steps one execution takes before others get the lock.
const SLICE: usize = 200;

#[derive(Clone, Debug)]
pub struct Limits {
    /// Bytes of one step's data.
    pub payload: usize,
    /// Bytes of all variables of one scope.
    pub vars: usize,
    pub events: u64,
    /// Bytes of data kept in one execution's history.
    pub history_bytes: usize,
    /// Branches or items of one Parallel or Map running at once.
    pub concurrency: usize,
    /// Running paths of one execution.
    pub frames: usize,
    /// Running executions per sandbox.
    pub running: usize,
    /// Bytes of history kept per sandbox; the oldest finished executions lose theirs first.
    pub kept_history: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            payload: 262_144,
            vars: 10 * 1024 * 1024,
            events: 25_000,
            history_bytes: 32 * 1024 * 1024,
            concurrency: 40,
            frames: 256,
            running: 100,
            kept_history: 128 * 1024 * 1024,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Status {
    Running,
    Succeeded,
    Failed,
    TimedOut,
    Aborted,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ExecInfo {
    /// The vendor's identifier (an ARN, a resource name): the key of the execution.
    pub id: String,
    pub name: String,
    /// Unique per start, so a reused name is a different execution.
    pub uid: String,
    pub input: Value,
    /// The role or service account tasks run as.
    pub role: String,
    pub start_ms: i64,
    /// Internal calls above this execution (RFC 0012).
    pub depth: u8,
    /// Facade data.
    pub meta: Value,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Execution {
    #[serde(flatten)]
    pub info: ExecInfo,
    pub status: Status,
    pub stop_ms: Option<i64>,
    pub output: Value,
    pub error: Option<WorkflowError>,
    pub events: u64,
    history_bytes: usize,
    /// Whether events are kept for reading.
    recorded: bool,
    deadline_ms: Option<i64>,
    frames: BTreeMap<u32, Frame>,
    next_frame: u32,
    /// Where an unsuccessful execution stopped, for [`WorkflowEngine::redrive`].
    #[serde(default)]
    resume: Option<Box<Frame>>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Event {
    pub id: u64,
    pub previous: u64,
    pub ms: i64,
    pub kind: String,
    /// The step's name and type; empty for events of the execution.
    pub step: String,
    pub ty: String,
    pub data: Value,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
enum Role {
    Root,
    Branch(usize),
    Item(usize),
    Try,
    Call,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Frame {
    parent: Option<u32>,
    role: Role,
    block: usize,
    step: String,
    data: Value,
    vars: Vars,
    /// Variables every branch reads and writes, with the frame that owns each.
    shared: Vec<(String, u32)>,
    item: Option<(usize, Value)>,
    previous: u64,
    entered_ms: i64,
    /// Attempts used by each retrier of the current step.
    attempts: Vec<u32>,
    retry_count: u32,
    phase: Phase,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
enum Phase {
    /// About to run `step`; `entered` when a retry runs it again.
    Ready {
        entered: bool,
    },
    Sleep {
        until_ms: i64,
        retry: bool,
    },
    Task(Box<TaskState>),
    Join(Box<Join>),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct TaskState {
    token: String,
    input: Value,
    deadline_ms: Option<i64>,
    heartbeat_ms: Option<u64>,
    beat_by_ms: Option<i64>,
    stage: Stage,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
enum Stage {
    Start,
    /// The call is in flight; `early` holds a callback that beat its response.
    Running {
        early: Option<Result<Value, WorkflowError>>,
    },
    Poll {
        at_ms: i64,
        state: Value,
    },
    Polling {
        state: Value,
    },
    Callback,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Join {
    /// Inputs not yet started: `(index, block, data)`.
    waiting: Vec<(usize, usize, Value, Option<Value>)>,
    results: Vec<Value>,
    live: Vec<u32>,
    limit: usize,
    map: bool,
    /// Handed to each branch.
    #[serde(default)]
    shared: Vec<(String, u32)>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Active {
    uid: String,
    wake_ms: Option<i64>,
    /// Frames with a call in flight, to restart them if this process did not start them.
    running: Vec<u32>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Token {
    exec: String,
    uid: String,
    frame: u32,
}

/// What a runner knows about the execution calling it.
#[derive(Clone, Debug)]
pub struct TaskCtx {
    pub sandbox: SandboxId,
    pub exec: ExecInfo,
    pub step: String,
    pub token: String,
}

/// What an expression can see.
pub struct Env<'a> {
    pub data: &'a Value,
    pub result: Option<&'a Value>,
    pub error: Option<&'a WorkflowError>,
    pub vars: &'a Vars,
    pub exec: &'a ExecInfo,
    pub step: &'a str,
    pub entered_ms: i64,
    pub retry_count: u32,
    pub token: Option<&'a str>,
    /// The index and value of the current Map item.
    pub item: Option<(usize, &'a Value)>,
    pub now_ms: i64,
    /// Differs for every evaluation site, and is the same on a replay.
    pub seed: [u8; 32],
}

#[derive(Debug, PartialEq, Eq)]
pub enum StartError {
    AlreadyExists,
    TooManyRunning,
    InputTooLarge,
}

#[derive(Debug, PartialEq, Eq)]
pub enum RedriveError {
    /// There is no such execution, or it did not end unsuccessfully.
    NotRedrivable,
    TooManyRunning,
}

#[derive(Debug, PartialEq, Eq)]
pub enum TaskError {
    /// No execution of this sandbox handed out the token.
    Unknown,
    /// The task already finished or timed out.
    Gone,
}

pub struct StartRequest {
    pub id: String,
    pub name: String,
    pub program: Program,
    pub input: Value,
    pub role: String,
    pub depth: u8,
    pub meta: Value,
    pub record_history: bool,
}

struct Spawn {
    frame: u32,
    task: Value,
    ctx: TaskCtx,
    /// The input of a first call, or the state of a poll.
    value: Value,
    poll: bool,
}

struct Inner {
    clock: Arc<dyn Clock>,
    ids: Arc<dyn mcle_sdk::IdGen>,
    execs: Store<Execution>,
    programs: Store<Program>,
    /// Events as JSON text, which takes a fraction of the memory of a parsed value.
    history: Store<String>,
    /// `(finished at, bytes)` of each finished execution's history.
    kept: Store<(i64, usize)>,
    tokens: Store<Token>,
    active: Store<Active>,
    index: Store<bool>,
    dialect: Arc<dyn Dialect>,
    runner: Arc<dyn TaskRunner>,
    limits: Limits,
    lock: Mutex<()>,
    sandboxes: Mutex<BTreeSet<SandboxId>>,
    /// `(sandbox, uid, frame)` of the calls this process has in flight.
    live: Mutex<HashSet<(SandboxId, String, u32)>>,
    /// The tasks making those calls, to stop them when state is replaced.
    calls: Mutex<HashMap<(SandboxId, String, u32), [AbortHandle; 2]>>,
    /// Counts replacements of state; a call made before one records nothing.
    generation: AtomicU64,
    cache: Mutex<HashMap<(SandboxId, String), Arc<Program>>>,
}

#[derive(Clone)]
pub struct WorkflowEngine(Arc<Inner>);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Serialized size, without building the string.
pub(crate) fn size(v: &impl Serialize) -> usize {
    struct Count(usize);
    impl std::io::Write for Count {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0 += b.len();
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut c = Count(0);
    let _ = serde_json::to_writer(&mut c, v);
    c.0
}

fn hash(parts: &[&str]) -> [u8; 32] {
    let mut h = Sha256::new();
    for p in parts {
        h.update(p.as_bytes());
        h.update([0]);
    }
    h.finalize().into()
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

fn event_key(uid: &str, id: u64) -> String {
    format!("{uid}/{id:08}")
}

/// One transition of one execution: the record plus what it will write.
struct Turn<'a> {
    inner: &'a Inner,
    sb: &'a SandboxId,
    program: Arc<Program>,
    x: Execution,
    now: i64,
    spawns: Vec<Spawn>,
}

impl WorkflowEngine {
    /// `name` separates the state of engines of different dialects.
    pub fn new(
        host: &Host,
        name: &'static str,
        dialect: Arc<dyn Dialect>,
        runner: Arc<dyn TaskRunner>,
        limits: Limits,
    ) -> Self {
        macro_rules! store {
            ($kind:literal) => {
                Store::new(host.state.clone(), ns(name, $kind))
            };
        }
        let engine = WorkflowEngine(Arc::new(Inner {
            clock: host.clock.clone(),
            ids: host.ids.clone(),
            execs: store!("exec"),
            programs: store!("program"),
            history: store!("history"),
            kept: store!("kept"),
            tokens: store!("token"),
            active: store!("active"),
            index: store!("live"),
            dialect,
            runner,
            limits,
            lock: Mutex::new(()),
            sandboxes: Mutex::new(BTreeSet::new()),
            live: Mutex::new(HashSet::new()),
            calls: Mutex::default(),
            generation: AtomicU64::new(0),
            cache: Mutex::new(HashMap::new()),
        }));
        engine.schedule();
        engine
    }

    /// Runs due timers until the engine is dropped.
    fn schedule(&self) {
        let weak: Weak<Inner> = Arc::downgrade(&self.0);
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            rt.spawn(async move {
                loop {
                    tokio::time::sleep(TICK).await;
                    let Some(inner) = weak.upgrade() else { break };
                    WorkflowEngine(inner).tick();
                }
            });
        }
    }

    /// Makes the scheduler look at a sandbox whose state may have been imported.
    pub fn watch(&self, sb: &SandboxId) {
        lock(&self.0.sandboxes).insert(sb.clone());
    }

    /// State was replaced: stops the calls made for the old one. Executions of the new one
    /// carry on at the next tick.
    pub fn restart(&self, sandboxes: &[SandboxId]) {
        let inner = &self.0;
        let _guard = lock(&inner.lock);
        inner.generation.fetch_add(1, Ordering::SeqCst);
        for (_, tasks) in lock(&inner.calls).drain() {
            tasks.iter().for_each(AbortHandle::abort);
        }
        lock(&inner.live).clear();
        lock(&inner.cache).clear();
        lock(&inner.sandboxes).extend(sandboxes.iter().cloned());
    }

    fn tick(&self) {
        let inner = &self.0;
        let index = SandboxId::default_id();
        let mut sandboxes = lock(&inner.sandboxes).clone();
        for (sb, _) in inner.index.list(&index, "") {
            sandboxes.insert(SandboxId(sb));
        }
        let now = self.now();
        for sb in sandboxes {
            for (id, a) in inner.active.list(&sb, "") {
                let orphan = a
                    .running
                    .iter()
                    .any(|f| !lock(&inner.live).contains(&(sb.clone(), a.uid.clone(), *f)));
                if orphan || a.wake_ms.is_some_and(|w| w <= now) {
                    self.drive(&sb, &id);
                }
            }
        }
    }

    fn now(&self) -> i64 {
        (self.0.clock.now().unix_timestamp_nanos() / 1_000_000) as i64
    }

    fn turn<'a>(&'a self, sb: &'a SandboxId, id: &str) -> Option<Turn<'a>> {
        let x = self.0.execs.get(sb, id)?;
        let key = (sb.clone(), x.info.uid.clone());
        let cached = lock(&self.0.cache).get(&key).cloned();
        let program = match cached {
            Some(p) => p,
            None => {
                let p = Arc::new(self.0.programs.get(sb, &x.info.uid)?);
                lock(&self.0.cache).insert(key, p.clone());
                p
            }
        };
        Some(Turn {
            inner: &self.0,
            sb,
            program,
            x,
            now: self.now(),
            spawns: Vec::new(),
        })
    }

    pub fn start(&self, sb: &SandboxId, req: StartRequest) -> Result<Execution, StartError> {
        let inner = &self.0;
        if too_deep(&req.input) || too_deep(&req.meta) || size(&req.input) > inner.limits.payload {
            return Err(StartError::InputTooLarge);
        }
        let now = self.now();
        {
            let _guard = lock(&inner.lock);
            if inner.execs.get(sb, &req.id).is_some() {
                return Err(StartError::AlreadyExists);
            }
            if inner.active.list(sb, "").len() >= inner.limits.running {
                return Err(StartError::TooManyRunning);
            }
            let uid = inner.ids.uuid().to_string();
            let entry = req.program.blocks.first().map(|b| b.start.clone());
            let root = Frame {
                parent: None,
                role: Role::Root,
                block: 0,
                step: entry.unwrap_or_default(),
                data: req.input.clone(),
                vars: Map::new(),
                shared: Vec::new(),
                item: None,
                previous: 0,
                entered_ms: now,
                attempts: Vec::new(),
                retry_count: 0,
                phase: Phase::Ready { entered: false },
            };
            let x = Execution {
                info: ExecInfo {
                    id: req.id.clone(),
                    name: req.name,
                    uid: uid.clone(),
                    input: req.input.clone(),
                    role: req.role,
                    start_ms: now,
                    depth: req.depth,
                    meta: req.meta,
                },
                status: Status::Running,
                stop_ms: None,
                output: Value::Null,
                error: None,
                events: 0,
                history_bytes: 0,
                recorded: req.record_history,
                deadline_ms: req.program.timeout_ms.map(|t| after(now, t)),
                frames: BTreeMap::from([(0, root)]),
                next_frame: 1,
                resume: None,
            };
            let _ = inner.programs.put(sb, &uid, &req.program);
            let mut turn = Turn {
                inner,
                sb,
                program: Arc::new(req.program),
                x,
                now,
                spawns: Vec::new(),
            };
            turn.event(0, "ExecutionStarted", json!({ "input": req.input }));
            turn.store();
            lock(&inner.sandboxes).insert(sb.clone());
            let _ = inner.index.put(&SandboxId::default_id(), &sb.0, &true);
        }
        self.drive(sb, &req.id);
        inner
            .execs
            .get(sb, &req.id)
            .ok_or(StartError::AlreadyExists)
    }

    /// Runs an unsuccessful execution again from the step it stopped at, which starts over.
    /// `meta` replaces the facade data; `data` goes into the history event.
    pub fn redrive(
        &self,
        sb: &SandboxId,
        id: &str,
        meta: Value,
        data: Value,
    ) -> Result<Execution, RedriveError> {
        let inner = &self.0;
        {
            let _guard = lock(&inner.lock);
            let mut turn = self.turn(sb, id).ok_or(RedriveError::NotRedrivable)?;
            if turn.x.status == Status::Running {
                return Err(RedriveError::NotRedrivable);
            }
            let mut root = turn.x.resume.take().ok_or(RedriveError::NotRedrivable)?;
            if inner.active.list(sb, "").len() >= inner.limits.running {
                return Err(RedriveError::TooManyRunning);
            }
            root.phase = Phase::Ready { entered: false };
            root.previous = turn.x.events;
            root.attempts.clear();
            root.retry_count = 0;
            turn.x.frames = BTreeMap::from([(0, *root)]);
            turn.x.next_frame = 1;
            turn.x.status = Status::Running;
            turn.x.stop_ms = None;
            turn.x.error = None;
            turn.x.output = Value::Null;
            turn.x.info.meta = meta;
            turn.x.deadline_ms = turn.program.timeout_ms.map(|t| after(turn.now, t));
            turn.event(0, "ExecutionRedriven", data);
            turn.store();
            lock(&inner.sandboxes).insert(sb.clone());
            let _ = inner.index.put(&SandboxId::default_id(), &sb.0, &true);
        }
        self.drive(sb, id);
        inner.execs.get(sb, id).ok_or(RedriveError::NotRedrivable)
    }

    /// Waits for an execution to finish; stops it after `timeout` of real time.
    pub async fn wait(&self, sb: &SandboxId, id: &str, timeout: Duration) -> Option<Execution> {
        let started = std::time::Instant::now();
        loop {
            let x = self.get(sb, id)?;
            if x.status != Status::Running {
                return Some(x);
            }
            if started.elapsed() > timeout {
                self.finish_now(sb, id, Status::TimedOut, None);
                return self.get(sb, id);
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    pub fn get(&self, sb: &SandboxId, id: &str) -> Option<Execution> {
        self.watch(sb);
        self.0.execs.get(sb, id)
    }

    pub fn list(&self, sb: &SandboxId) -> Vec<Execution> {
        self.watch(sb);
        self.0
            .execs
            .list(sb, "")
            .into_iter()
            .map(|(_, x)| x)
            .collect()
    }

    pub fn history(&self, sb: &SandboxId, x: &Execution) -> Vec<Event> {
        self.0
            .history
            .list(sb, &format!("{}/", x.info.uid))
            .into_iter()
            .filter_map(|(_, e)| serde_json::from_str(&e).ok())
            .collect()
    }

    /// Aborts a running execution. `false` if there is none.
    pub fn stop(&self, sb: &SandboxId, id: &str, error: WorkflowError) -> bool {
        self.finish_now(sb, id, Status::Aborted, Some(error))
    }

    fn finish_now(
        &self,
        sb: &SandboxId,
        id: &str,
        status: Status,
        error: Option<WorkflowError>,
    ) -> bool {
        let _guard = lock(&self.0.lock);
        let Some(mut turn) = self.turn(sb, id) else {
            return false;
        };
        if turn.x.status != Status::Running {
            return false;
        }
        let error = error.or_else(|| Some(turn.inner.dialect.timeout_error(false)));
        turn.finish(status, Value::Null, error);
        turn.store();
        true
    }

    fn token(&self, sb: &SandboxId, token: &str) -> Result<Token, TaskError> {
        self.watch(sb);
        self.0.tokens.get(sb, token).ok_or(TaskError::Unknown)
    }

    /// Completes a task waiting for its token.
    pub fn complete(
        &self,
        sb: &SandboxId,
        token: &str,
        result: Result<Value, WorkflowError>,
    ) -> Result<(), TaskError> {
        let t = self.token(sb, token)?;
        {
            let _guard = lock(&self.0.lock);
            let mut turn = self.turn(sb, &t.exec).ok_or(TaskError::Gone)?;
            let result = result.and_then(|v| turn.shallow(&v).map(|()| v));
            let state = turn.task_state(&t, token).ok_or(TaskError::Gone)?;
            match &mut state.stage {
                Stage::Running { early } => *early = Some(result),
                _ => turn.task_done(t.frame, result),
            }
            turn.store();
        }
        self.drive(sb, &t.exec);
        Ok(())
    }

    pub fn heartbeat(&self, sb: &SandboxId, token: &str) -> Result<(), TaskError> {
        let t = self.token(sb, token)?;
        let _guard = lock(&self.0.lock);
        let mut turn = self.turn(sb, &t.exec).ok_or(TaskError::Gone)?;
        let now = turn.now;
        let state = turn.task_state(&t, token).ok_or(TaskError::Gone)?;
        state.beat_by_ms = state.heartbeat_ms.map(|h| after(now, h));
        turn.store();
        Ok(())
    }

    /// Hands the oldest waiting task that `wanted` accepts to a worker: its token and input.
    pub fn claim(
        &self,
        sb: &SandboxId,
        wanted: impl Fn(&Value) -> bool,
        started: Value,
    ) -> Option<(String, Value)> {
        self.watch(sb);
        let _guard = lock(&self.0.lock);
        let mut active: Vec<Execution> = self
            .0
            .active
            .list(sb, "")
            .into_iter()
            .filter_map(|(id, _)| self.0.execs.get(sb, &id))
            .collect();
        active.sort_by_key(|x| (x.info.start_ms, x.info.id.clone()));
        for x in active {
            let Some(mut turn) = self.turn(sb, &x.info.id) else {
                continue;
            };
            let found = turn.x.frames.iter().find_map(|(id, f)| {
                let Phase::Task(t) = &f.phase else {
                    return None;
                };
                let task = turn.task_of(f)?;
                let queued = task["queued"] == true && wanted(task);
                // Unclaimed queued tasks stay in `Start`.
                (queued && matches!(t.stage, Stage::Start))
                    .then(|| (*id, t.token.clone(), t.input.clone()))
            });
            if let Some((frame, token, input)) = found {
                if let Some(Frame {
                    phase: Phase::Task(t),
                    ..
                }) = turn.x.frames.get_mut(&frame)
                {
                    t.stage = Stage::Callback;
                    t.beat_by_ms = t.heartbeat_ms.map(|h| after(turn.now, h));
                }
                let mut data = started;
                data["task"] = turn.scheduled(frame);
                turn.event(frame, "TaskStarted", data);
                turn.store();
                return Some((token, input));
            }
        }
        None
    }

    /// Runs an execution until it waits for something.
    pub fn drive(&self, sb: &SandboxId, id: &str) {
        let spawns = {
            let _guard = lock(&self.0.lock);
            let Some(mut turn) = self.turn(sb, id) else {
                self.0.active.delete(sb, id);
                return;
            };
            for _ in 0..SLICE {
                if turn.x.status != Status::Running || !turn.step_once() {
                    break;
                }
            }
            turn.store();
            std::mem::take(&mut turn.spawns)
        };
        for spawn in spawns {
            self.spawn(sb.clone(), spawn);
        }
    }

    fn spawn(&self, sb: SandboxId, s: Spawn) {
        let engine = self.clone();
        let Ok(rt) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let key = (sb.clone(), s.ctx.exec.uid.clone(), s.frame);
        let mut calls = lock(&self.0.calls);
        let generation = self.0.generation.load(Ordering::SeqCst);
        let call = rt.spawn({
            let runner = self.0.runner.clone();
            let (ctx, task, value, poll) = (s.ctx.clone(), s.task, s.value, s.poll);
            async move {
                match poll {
                    true => runner.poll(&ctx, &task, value).await,
                    false => runner.start(&ctx, &task, value).await,
                }
            }
        });
        let stop = call.abort_handle();
        let slot = key.clone();
        // A panicking runner must fail the task, not leave it running for ever.
        let outer = rt.spawn(async move {
            let outcome = call.await.unwrap_or_else(|_| {
                TaskPoll::Done(Err(WorkflowError::fatal(
                    "States.Runtime",
                    "MCLE: the task call failed internally",
                )))
            });
            let id = s.ctx.exec.id.clone();
            {
                let _guard = lock(&engine.0.lock);
                if engine.0.generation.load(Ordering::SeqCst) != generation {
                    return;
                }
                lock(&engine.0.calls).remove(&key);
                lock(&engine.0.live).remove(&key);
                let Some(mut turn) = engine.turn(&sb, &id) else {
                    return;
                };
                if turn.x.info.uid != s.ctx.exec.uid {
                    return;
                }
                turn.outcome(s.frame, &s.ctx.token, s.poll, outcome);
                turn.store();
            }
            engine.drive(&sb, &id);
        });
        calls.insert(slot, [outer.abort_handle(), stop]);
    }
}

fn ns(engine: &str, kind: &str) -> &'static str {
    // Engines are created once per facade, so the leak is bounded.
    Box::leak(format!("workflow-{engine}-{kind}").into_boxed_str())
}

fn after(now: i64, ms: u64) -> i64 {
    now.saturating_add(i64::try_from(ms).unwrap_or(i64::MAX))
}

fn duration_ms(v: &Value) -> Option<u64> {
    v["ms"].as_u64()
}

impl Turn<'_> {
    fn store(&mut self) {
        let id = self.x.info.id.clone();
        if self.x.status == Status::Running {
            let mut a = Active {
                uid: self.x.info.uid.clone(),
                wake_ms: self.x.deadline_ms,
                running: Vec::new(),
            };
            for (fid, f) in &self.x.frames {
                let wakes = match &f.phase {
                    Phase::Ready { .. } => vec![Some(self.now)],
                    Phase::Sleep { until_ms, .. } => vec![Some(*until_ms)],
                    Phase::Join(_) => vec![],
                    Phase::Task(t) => {
                        let stage = match &t.stage {
                            Stage::Running { .. } | Stage::Polling { .. } => {
                                a.running.push(*fid);
                                None
                            }
                            Stage::Poll { at_ms, .. } => Some(*at_ms),
                            Stage::Start => (self.task_of(f).is_none_or(|t| t["queued"] != true))
                                .then_some(self.now),
                            Stage::Callback => None,
                        };
                        vec![stage, t.deadline_ms, t.beat_by_ms]
                    }
                };
                for w in wakes.into_iter().flatten() {
                    a.wake_ms = Some(a.wake_ms.map_or(w, |x| x.min(w)));
                }
            }
            let _ = self.inner.active.put(self.sb, &id, &a);
        } else {
            self.inner.active.delete(self.sb, &id);
            lock(&self.inner.cache).remove(&(self.sb.clone(), self.x.info.uid.clone()));
        }
        let _ = self.inner.execs.put(self.sb, &id, &self.x);
    }

    fn event(&mut self, frame: u32, kind: &str, data: Value) {
        let previous = self.x.frames.get(&frame).map_or(0, |f| f.previous);
        let step = match self.x.frames.get(&frame) {
            Some(f) if !kind.starts_with("Execution") => Some((f.step.clone(), f.block)),
            _ => None,
        };
        let (step, ty) = match step {
            Some((s, b)) => {
                let ty = self.program.blocks.get(b).and_then(|b| b.steps.get(&s));
                (s.clone(), ty.map(|s| s.ty.clone()).unwrap_or_default())
            }
            None => Default::default(),
        };
        self.x.events += 1;
        self.x.history_bytes += size(&data) + 128;
        let id = self.x.events;
        if let Some(f) = self.x.frames.get_mut(&frame) {
            f.previous = id;
        }
        let e = Event {
            id,
            previous: if kind == "ExecutionStarted" {
                0
            } else {
                previous
            },
            ms: self.now,
            kind: kind.into(),
            step,
            ty,
            data,
        };
        if !self.x.recorded {
            return;
        }
        if let Ok(text) = serde_json::to_string(&e) {
            let key = event_key(&self.x.info.uid, id);
            let _ = self.inner.history.put(self.sb, &key, &text);
        }
    }

    fn step_of(&self, f: &Frame) -> Option<&Step> {
        self.program.blocks.get(f.block)?.steps.get(&f.step)
    }

    fn task_of(&self, f: &Frame) -> Option<&Value> {
        match &self.step_of(f)?.node {
            Node::Task { task, .. } => Some(task),
            _ => None,
        }
    }

    fn task_state(&mut self, t: &Token, token: &str) -> Option<&mut TaskState> {
        if self.x.status != Status::Running || self.x.info.uid != t.uid {
            return None;
        }
        match &mut self.x.frames.get_mut(&t.frame)?.phase {
            Phase::Task(s) if s.token == token => Some(s),
            _ => None,
        }
    }

    fn finish(&mut self, status: Status, output: Value, error: Option<WorkflowError>) {
        let (kind, data) = match (status, &error) {
            (Status::Succeeded, _) => ("ExecutionSucceeded", json!({ "output": output })),
            (s, e) => (
                match s {
                    Status::TimedOut => "ExecutionTimedOut",
                    Status::Aborted => "ExecutionAborted",
                    _ => "ExecutionFailed",
                },
                json!({
                    "error": e.as_ref().map(|e| e.error.clone()),
                    "cause": e.as_ref().map(|e| e.cause.clone()),
                }),
            ),
        };
        // The terminal event follows whatever happened last.
        if let Some(root) = self.x.frames.get_mut(&0) {
            root.previous = self.x.events;
        }
        self.event(0, kind, data);
        self.x.status = status;
        self.x.stop_ms = Some(self.now);
        self.x.output = output;
        self.x.error = error;
        if status != Status::Succeeded && self.x.recorded {
            self.x.resume = self.x.frames.remove(&0).map(Box::new);
        }
        self.x.frames.clear();
        if self.x.recorded {
            self.forget_old_histories();
        }
    }

    fn forget_old_histories(&self) {
        let inner = self.inner;
        let _ = inner
            .kept
            .put(self.sb, &self.x.info.uid, &(self.now, self.x.history_bytes));
        let mut all = inner.kept.list(self.sb, "");
        let mut total: usize = all.iter().map(|(_, (_, bytes))| bytes).sum();
        all.sort_by_key(|(_, (finished, _))| *finished);
        for (uid, (_, bytes)) in all {
            if total <= inner.limits.kept_history || uid == self.x.info.uid {
                break;
            }
            for (key, _) in inner.history.list(self.sb, &format!("{uid}/")) {
                inner.history.delete(self.sb, &key);
            }
            inner.kept.delete(self.sb, &uid);
            total -= bytes;
        }
    }

    /// Runs one due frame. `false` when nothing is due.
    fn step_once(&mut self) -> bool {
        if self.x.deadline_ms.is_some_and(|d| d <= self.now) {
            let e = self.inner.dialect.timeout_error(false);
            self.finish(Status::TimedOut, Value::Null, Some(e));
            return false;
        }
        if self.x.events >= self.inner.limits.events {
            let e = self.inner.dialect.limit_error("events");
            self.finish(Status::Failed, Value::Null, Some(e));
            return false;
        }
        if self.x.history_bytes > self.inner.limits.history_bytes {
            let e = self.inner.dialect.limit_error("history");
            self.finish(Status::Failed, Value::Null, Some(e));
            return false;
        }
        let now = self.now;
        let due = self.x.frames.iter().find_map(|(id, f)| {
            let due = match &f.phase {
                Phase::Ready { .. } => true,
                Phase::Sleep { until_ms, .. } => *until_ms <= now,
                Phase::Join(_) => false,
                Phase::Task(t) => {
                    t.deadline_ms.is_some_and(|d| d <= now)
                        || t.beat_by_ms.is_some_and(|d| d <= now)
                        || match &t.stage {
                            Stage::Start => self.task_of(f).is_none_or(|t| t["queued"] != true),
                            Stage::Poll { at_ms, .. } => *at_ms <= now,
                            Stage::Running { .. } | Stage::Polling { .. } => {
                                let key = (self.sb.clone(), self.x.info.uid.clone(), *id);
                                !lock(&self.inner.live).contains(&key)
                            }
                            Stage::Callback => false,
                        }
                }
            };
            due.then_some(*id)
        });
        let Some(id) = due else { return false };
        self.share(id, true);
        match self.x.frames.get(&id).map(|f| f.phase.clone()) {
            Some(Phase::Ready { entered }) => self.enter(id, entered),
            Some(Phase::Sleep { retry: true, .. }) => {
                self.phase(id, Phase::Ready { entered: true });
            }
            Some(Phase::Sleep { .. }) => self.wake(id),
            Some(Phase::Task(t)) => self.task_due(id, &t),
            _ => {}
        }
        true
    }

    /// Copies shared variables from their owners before a step, or back after it.
    fn share(&mut self, id: u32, into: bool) {
        let Some(f) = self.x.frames.get(&id) else {
            return;
        };
        for (name, owner) in f.shared.clone() {
            let (from, to) = if into { (owner, id) } else { (id, owner) };
            let value = self.x.frames.get(&from).and_then(|f| f.vars.get(&name));
            if let Some(value) = value.cloned() {
                if let Some(f) = self.x.frames.get_mut(&to) {
                    f.vars.insert(name, value);
                }
            }
        }
    }

    fn phase(&mut self, id: u32, phase: Phase) {
        if let Some(f) = self.x.frames.get_mut(&id) {
            f.phase = phase;
        }
    }

    fn env<'e>(&'e self, f: &'e Frame, id: u32) -> Env<'e> {
        Env {
            data: &f.data,
            result: None,
            error: None,
            vars: &f.vars,
            exec: &self.x.info,
            step: &f.step,
            entered_ms: f.entered_ms,
            retry_count: f.retry_count,
            token: None,
            item: f.item.as_ref().map(|(i, v)| (*i, v)),
            now_ms: self.now,
            seed: hash(&[
                &self.x.info.uid,
                &id.to_string(),
                &self.x.events.to_string(),
            ]),
        }
    }

    /// Refuses a value nested too deeply to keep.
    fn shallow(&self, v: &Value) -> Result<(), WorkflowError> {
        match too_deep(v) {
            true => Err(self.inner.dialect.limit_error("nesting")),
            false => Ok(()),
        }
    }

    fn eval(&self, id: u32, expr: &Value) -> Result<Value, WorkflowError> {
        let f = self.x.frames.get(&id).ok_or_else(gone)?;
        self.inner.dialect.eval(expr, &self.env(f, id))
    }

    /// Applies an output expression, updating the frame's data and variables.
    fn apply(
        &mut self,
        id: u32,
        expr: &Value,
        result: Option<&Value>,
        error: Option<&WorkflowError>,
    ) -> Result<(), WorkflowError> {
        // Read and write shared variables here, so a result arriving between turns does not
        // put back what another branch has since changed.
        self.share(id, true);
        let f = self.x.frames.get(&id).ok_or_else(gone)?;
        let mut vars = f.vars.clone();
        let data = self.inner.dialect.apply(
            expr,
            &Env {
                result,
                error,
                ..self.env(f, id)
            },
            &mut vars,
        )?;
        self.shallow(&data)?;
        vars.values().try_for_each(|v| self.shallow(v))?;
        if size(&data) > self.inner.limits.payload {
            return Err(self.inner.dialect.limit_error("payload"));
        }
        if size(&vars) > self.inner.limits.vars {
            return Err(self.inner.dialect.limit_error("variables"));
        }
        if let Some(f) = self.x.frames.get_mut(&id) {
            f.data = data;
            f.vars = vars;
        }
        self.share(id, false);
        Ok(())
    }

    fn enter(&mut self, id: u32, entered: bool) {
        let Some(f) = self.x.frames.get(&id) else {
            return;
        };
        // An empty block ends here, from the step loop: ending it where it starts would recurse
        // once for each of a join's empty branches.
        if f.step.is_empty() {
            return self.end(id, None);
        }
        let Some(step) = self.step_of(f).cloned() else {
            let e = WorkflowError::fatal(
                "States.Runtime",
                format!("MCLE: the definition has no step {}", f.step),
            );
            return self.fail(id, e);
        };
        if !entered {
            let (now, data) = (self.now, f.data.clone());
            if let Some(f) = self.x.frames.get_mut(&id) {
                f.entered_ms = now;
                f.attempts.clear();
                f.retry_count = 0;
            }
            self.event(id, "StateEntered", json!({ "input": data }));
        }
        if let Err(e) = self.run(id, &step) {
            self.fail(id, e);
        }
    }

    fn run(&mut self, id: u32, step: &Step) -> Result<(), WorkflowError> {
        match &step.node {
            Node::Task {
                input,
                timeout,
                heartbeat,
                task,
                ..
            } => {
                let token = hex(&hash(&[
                    &self.sb.0,
                    &self.x.info.uid,
                    &id.to_string(),
                    &self.x.events.to_string(),
                ]));
                let f = self.x.frames.get(&id).ok_or_else(gone)?;
                let input = self.inner.dialect.eval(
                    input,
                    &Env {
                        token: Some(&token),
                        ..self.env(f, id)
                    },
                )?;
                self.shallow(&input)?;
                if size(&input) > self.inner.limits.payload {
                    return Err(self.inner.dialect.limit_error("payload"));
                }
                let seconds = |e: &Option<Value>| -> Result<Option<u64>, WorkflowError> {
                    e.as_ref()
                        .map(|e| self.eval(id, e).map(|v| duration_ms(&v)))
                        .transpose()
                        .map(Option::flatten)
                };
                let (timeout, heartbeat) = (seconds(timeout)?, seconds(heartbeat)?);
                let _ = self.inner.tokens.put(
                    self.sb,
                    &token,
                    &Token {
                        exec: self.x.info.id.clone(),
                        uid: self.x.info.uid.clone(),
                        frame: id,
                    },
                );
                let data = json!({
                    "task": task, "input": input, "timeout_ms": timeout, "heartbeat_ms": heartbeat,
                });
                self.event(id, "TaskScheduled", data);
                self.phase(
                    id,
                    Phase::Task(Box::new(TaskState {
                        token,
                        input,
                        deadline_ms: timeout.map(|t| after(self.now, t)),
                        heartbeat_ms: heartbeat,
                        beat_by_ms: None,
                        stage: Stage::Start,
                    })),
                );
            }
            Node::Assign { output } => {
                self.apply(id, output, None, None)?;
                self.leave(id, step.next.clone());
            }
            Node::Choice {
                branches,
                default,
                no_match,
            } => {
                let mut chosen = None;
                for (condition, next, output) in branches {
                    if self.eval(id, condition)? == Value::Bool(true) {
                        chosen = Some((next.clone(), output));
                        break;
                    }
                }
                let chosen = chosen.or_else(|| default.as_ref().map(|(n, o)| (n.clone(), o)));
                match chosen {
                    Some((next, output)) => {
                        self.apply(id, output, None, None)?;
                        // A choice with no target of its own falls through to the next step.
                        self.leave(id, next.or_else(|| step.next.clone()));
                    }
                    None => match no_match {
                        Some(e) => return Err(WorkflowError::new(e.clone(), "No choice matched")),
                        None => {
                            let next = step.next.clone();
                            self.leave(id, next);
                        }
                    },
                }
            }
            Node::Wait { until, .. } => {
                let v = self.eval(id, until)?;
                let at = v["at_ms"]
                    .as_i64()
                    .unwrap_or_else(|| after(self.now, duration_ms(&v).unwrap_or(0)));
                self.phase(
                    id,
                    Phase::Sleep {
                        until_ms: at,
                        retry: false,
                    },
                );
            }
            Node::Parallel {
                input,
                branches,
                shared,
                concurrency,
                ..
            } => {
                let data = self.eval(id, input)?;
                self.shallow(&data)?;
                let limit = self.concurrency(id, concurrency)?;
                let waiting = branches
                    .iter()
                    .enumerate()
                    .map(|(i, b)| (i, *b, data.clone(), None))
                    .collect();
                self.event(id, "BranchesStarted", json!({ "count": branches.len() }));
                self.join(id, waiting, limit, false, shared)?;
            }
            Node::Map {
                input,
                items,
                selector,
                body,
                concurrency,
                shared,
                ..
            } => {
                let data = self.eval(id, input)?;
                let f = self.x.frames.get(&id).ok_or_else(gone)?;
                let items = self.inner.dialect.eval(
                    items,
                    &Env {
                        data: &data,
                        ..self.env(f, id)
                    },
                )?;
                let items = items.as_array().cloned().ok_or_else(|| {
                    WorkflowError::new("States.Runtime", "The items of a Map must be an array")
                })?;
                let mut waiting = Vec::with_capacity(items.len());
                let mut bytes = 0;
                for (i, item) in items.iter().enumerate() {
                    let v = self.inner.dialect.eval(
                        selector,
                        &Env {
                            data: &data,
                            item: Some((i, item)),
                            ..self.env(f, id)
                        },
                    )?;
                    self.shallow(&v)?;
                    bytes += size(&v);
                    if bytes > self.inner.limits.vars {
                        return Err(self.inner.dialect.limit_error("payload"));
                    }
                    waiting.push((i, *body, v, Some(item.clone())));
                }
                let limit = self.concurrency(id, concurrency)?;
                self.event(id, "BranchesStarted", json!({ "count": waiting.len() }));
                self.join(id, waiting, limit, true, shared)?;
            }
            Node::Call { block, args, .. } => {
                let args = self.eval(id, args)?;
                let vars = args.as_object().cloned().unwrap_or_default();
                vars.values().try_for_each(|v| self.shallow(v))?;
                let data = self.x.frames.get(&id).ok_or_else(gone)?.data.clone();
                self.child(id, Role::Call, *block, data, vars, Vec::new(), None)?;
            }
            Node::Try { block, .. } => {
                let f = self.x.frames.get(&id).ok_or_else(gone)?;
                let (data, vars, shared) = (f.data.clone(), f.vars.clone(), f.shared.clone());
                self.child(id, Role::Try, *block, data, vars, shared, None)?;
            }
            Node::Succeed { output } => {
                self.apply(id, output, None, None)?;
                self.event_exit(id);
                self.end(id, None);
            }
            Node::Fail { error } => {
                let v = self.eval(id, error)?;
                self.shallow(&v["value"])?;
                let text = |k: &str| v[k].as_str().unwrap_or_default().to_string();
                return Err(WorkflowError {
                    error: text("error"),
                    cause: text("cause"),
                    value: v["value"].clone(),
                    fatal: false,
                });
            }
            Node::Return { value } => {
                let v = self.eval(id, value)?;
                self.shallow(&v)?;
                self.event_exit(id);
                self.ret(id, v);
            }
        }
        Ok(())
    }

    fn concurrency(&mut self, id: u32, expr: &Value) -> Result<usize, WorkflowError> {
        let n = match expr {
            Value::Null => 0,
            e => self.eval(id, e)?.as_u64().unwrap_or(0),
        };
        let cap = self.inner.limits.concurrency;
        Ok(match usize::try_from(n).unwrap_or(cap) {
            0 => cap,
            n => n.min(cap),
        })
    }

    fn join(
        &mut self,
        id: u32,
        waiting: Vec<(usize, usize, Value, Option<Value>)>,
        limit: usize,
        map: bool,
        shared: &[String],
    ) -> Result<(), WorkflowError> {
        let mut waiting = waiting;
        waiting.reverse();
        let results = vec![Value::Null; waiting.len()];
        let mut owned = self
            .x
            .frames
            .get(&id)
            .map_or_else(Vec::new, |f| f.shared.clone());
        for name in shared {
            if !owned.iter().any(|(n, _)| n == name) {
                owned.push((name.clone(), id));
            }
        }
        self.phase(
            id,
            Phase::Join(Box::new(Join {
                waiting,
                results,
                live: Vec::new(),
                limit,
                map,
                shared: owned,
            })),
        );
        self.fill(id)
    }

    /// Starts waiting branches up to the limit, or finishes the join.
    fn fill(&mut self, id: u32) -> Result<(), WorkflowError> {
        loop {
            let Some(f) = self.x.frames.get_mut(&id) else {
                return Ok(());
            };
            let Phase::Join(j) = &mut f.phase else {
                return Ok(());
            };
            if j.live.len() >= j.limit {
                return Ok(());
            }
            let (map, shared) = (j.map, j.shared.clone());
            let Some((index, block, data, item)) = j.waiting.pop() else {
                if j.live.is_empty() {
                    let results = Value::Array(std::mem::take(&mut j.results));
                    self.event(id, "BranchesSucceeded", Value::Null);
                    return self.done_with(id, results);
                }
                return Ok(());
            };
            let vars = f.vars.clone();
            let role = match map {
                true => Role::Item(index),
                false => Role::Branch(index),
            };
            let item = item.map(|v| (index, v)).or_else(|| f.item.clone());
            let child = self.child(id, role, block, data, vars, shared, item)?;
            if let Some(Phase::Join(j)) = self.x.frames.get_mut(&id).map(|f| &mut f.phase) {
                j.live.push(child);
            }
            if map {
                let name = self.x.frames.get(&id).map(|f| f.step.clone());
                let data = json!({ "index": index, "map": name });
                self.event(child, "IterationStarted", data);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn child(
        &mut self,
        parent: u32,
        role: Role,
        block: usize,
        data: Value,
        vars: Vars,
        shared: Vec<(String, u32)>,
        item: Option<(usize, Value)>,
    ) -> Result<u32, WorkflowError> {
        if self.x.frames.len() >= self.inner.limits.frames {
            return Err(self.inner.dialect.limit_error("frames"));
        }
        let start = self.program.blocks.get(block).map(|b| b.start.clone());
        let previous = self.x.frames.get(&parent).map_or(0, |f| f.previous);
        let id = self.x.next_frame;
        self.x.next_frame += 1;
        if matches!(role, Role::Try | Role::Call) {
            // The parent waits in a join of one.
            self.phase(
                parent,
                Phase::Join(Box::new(Join {
                    waiting: Vec::new(),
                    results: vec![Value::Null],
                    live: vec![id],
                    limit: 1,
                    map: false,
                    shared: Vec::new(),
                })),
            );
        }
        self.x.frames.insert(
            id,
            Frame {
                parent: Some(parent),
                role,
                block,
                step: start.clone().unwrap_or_default(),
                data,
                vars,
                shared,
                item,
                previous,
                entered_ms: self.now,
                attempts: Vec::new(),
                retry_count: 0,
                phase: Phase::Ready { entered: false },
            },
        );
        Ok(id)
    }

    /// The step is over with `result`: apply its output and move on.
    fn done_with(&mut self, id: u32, result: Value) -> Result<(), WorkflowError> {
        let f = self.x.frames.get(&id).ok_or_else(gone)?;
        let step = self.step_of(f).cloned().ok_or_else(gone)?;
        match &step.node {
            Node::Task { output, .. }
            | Node::Parallel { output, .. }
            | Node::Map { output, .. }
            | Node::Call { output, .. } => self.apply(id, output, Some(&result), None)?,
            _ => {}
        }
        self.leave(id, step.next);
        Ok(())
    }

    fn wake(&mut self, id: u32) {
        let step = self
            .x
            .frames
            .get(&id)
            .and_then(|f| self.step_of(f))
            .cloned();
        let Some(step) = step else { return };
        if let Node::Wait { output, .. } = &step.node {
            if let Err(e) = self.apply(id, output, None, None) {
                return self.fail(id, e);
            }
        }
        self.leave(id, step.next);
    }

    fn event_exit(&mut self, id: u32) {
        let data = self
            .x
            .frames
            .get(&id)
            .map_or(Value::Null, |f| f.data.clone());
        self.event(id, "StateExited", json!({ "output": data }));
    }

    /// Records the step's exit and moves to `next`, leaving blocks that do not have it.
    fn leave(&mut self, id: u32, next: Option<String>) {
        self.event_exit(id);
        match next {
            Some(next) => self.go(id, next),
            None => self.end(id, None),
        }
    }

    fn go(&mut self, id: u32, next: String) {
        let Some(f) = self.x.frames.get(&id) else {
            return;
        };
        let here = self
            .program
            .blocks
            .get(f.block)
            .is_some_and(|b| b.steps.contains_key(&next));
        if here {
            if let Some(f) = self.x.frames.get_mut(&id) {
                f.step = next;
                f.phase = Phase::Ready { entered: false };
            }
        } else if f.role == Role::Try {
            let parent = self.collapse(id);
            if let Some(p) = parent {
                self.go(p, next);
            }
        } else {
            let e = WorkflowError::fatal(
                "States.Runtime",
                format!("MCLE: cannot go to step {next} from here"),
            );
            self.fail(id, e);
        }
    }

    /// Removes a `Try` frame, handing its variables to its parent.
    fn collapse(&mut self, id: u32) -> Option<u32> {
        let f = self.x.frames.remove(&id)?;
        let parent = f.parent?;
        if let Some(p) = self.x.frames.get_mut(&parent) {
            p.previous = f.previous;
            if f.role == Role::Try {
                for (k, v) in f.vars {
                    if p.vars.contains_key(&k) {
                        p.vars.insert(k, v);
                    }
                }
            }
        }
        Some(parent)
    }

    /// A block ran out of steps (or succeeded).
    fn end(&mut self, id: u32, value: Option<Value>) {
        let Some(f) = self.x.frames.get(&id) else {
            return;
        };
        let (role, parent) = (f.role, f.parent);
        let value = value.unwrap_or_else(|| f.data.clone());
        match role {
            Role::Root => self.finish(Status::Succeeded, value, None),
            Role::Try => {
                if let Some(p) = self.collapse(id) {
                    let step = self
                        .x
                        .frames
                        .get(&p)
                        .and_then(|f| self.step_of(f))
                        .and_then(|s| s.next.clone());
                    self.leave(p, step);
                }
            }
            Role::Call => {
                // Falling off a subworkflow returns nothing.
                self.collapse(id);
                if let Some(p) = parent {
                    if let Err(e) = self.done_with(p, Value::Null) {
                        self.fail(p, e);
                    }
                }
            }
            Role::Branch(i) | Role::Item(i) => {
                if matches!(role, Role::Item(_)) {
                    let data = self.iteration(parent, i);
                    self.event(id, "IterationSucceeded", data);
                }
                let previous = f_previous(&self.x, id);
                self.x.frames.remove(&id);
                let Some(p) = parent else { return };
                if let Some(f) = self.x.frames.get_mut(&p) {
                    f.previous = previous;
                    if let Phase::Join(j) = &mut f.phase {
                        j.live.retain(|c| *c != id);
                        if let Some(slot) = j.results.get_mut(i) {
                            *slot = value;
                        }
                        if size(&j.results) > self.inner.limits.payload {
                            let e = self.inner.dialect.limit_error("payload");
                            return self.fail(p, e);
                        }
                    }
                }
                if let Err(e) = self.fill(p) {
                    self.fail(p, e);
                }
            }
        }
    }

    fn iteration(&self, map: Option<u32>, index: usize) -> Value {
        let name = map.and_then(|p| self.x.frames.get(&p)).map(|f| &f.step);
        json!({ "index": index, "map": name })
    }

    /// Leaves the innermost call, or the execution, with a value.
    fn ret(&mut self, mut id: u32, value: Value) {
        loop {
            let Some(f) = self.x.frames.get(&id) else {
                return;
            };
            match (f.role, f.parent) {
                (Role::Root, _) => return self.finish(Status::Succeeded, value, None),
                (Role::Call, Some(p)) => {
                    self.collapse(id);
                    if let Err(e) = self.done_with(p, value) {
                        self.fail(p, e);
                    }
                    return;
                }
                (Role::Try, _) => match self.collapse(id) {
                    Some(p) => id = p,
                    None => return,
                },
                _ => {
                    let e = WorkflowError::fatal(
                        "States.Runtime",
                        "MCLE: return is not allowed inside a parallel branch",
                    );
                    return self.fail(id, e);
                }
            }
        }
    }

    /// Removes every frame below `id`.
    fn cancel_children(&mut self, id: u32) {
        let mut dead = vec![id];
        let mut i = 0;
        while i < dead.len() {
            let parent = dead[i];
            dead.extend(
                self.x
                    .frames
                    .iter()
                    .filter(|(_, f)| f.parent == Some(parent))
                    .map(|(id, _)| *id),
            );
            i += 1;
        }
        for d in dead.into_iter().skip(1) {
            self.x.frames.remove(&d);
        }
    }

    /// Handles an error at a frame's current step: retry, catch, or pass it up.
    fn fail(&mut self, id: u32, e: WorkflowError) {
        self.cancel_children(id);
        let Some(f) = self.x.frames.get(&id) else {
            return;
        };
        let handlers = self
            .step_of(f)
            .and_then(|s| s.node.handlers())
            .cloned()
            .unwrap_or_default();
        if !e.fatal {
            if let Some((i, r)) = self.matching(&handlers.retry, |r| &r.matches, &e) {
                let used = f.attempts.get(i).copied().unwrap_or(0);
                if used < r.max_attempts {
                    let delay = self.backoff(id, r, used);
                    let until = after(self.now, delay);
                    if let Some(f) = self.x.frames.get_mut(&id) {
                        f.attempts.resize(handlers.retry.len(), 0);
                        f.attempts[i] += 1;
                        f.retry_count += 1;
                        f.phase = Phase::Sleep {
                            until_ms: until,
                            retry: true,
                        };
                    }
                    return;
                }
            }
            if let Some((_, c)) = self.matching(&handlers.catch, |c: &Catch| &c.matches, &e) {
                return match self.apply(id, &c.output, None, Some(&e)) {
                    Ok(()) => self.leave(id, c.next.clone()),
                    Err(e2) => self.propagate(id, e2),
                };
            }
        }
        self.propagate(id, e);
    }

    fn matching<'h, H>(
        &self,
        all: &'h [H],
        pred: impl Fn(&H) -> &Value,
        e: &WorkflowError,
    ) -> Option<(usize, &'h H)> {
        all.iter()
            .enumerate()
            .find(|(_, h)| self.inner.dialect.matches(pred(h), e))
    }

    fn backoff(&self, id: u32, r: &Retry, used: u32) -> u64 {
        let mut ms = r.interval_ms as f64 * r.backoff.powi(used.min(1000) as i32);
        if let Some(max) = r.max_delay_ms {
            ms = ms.min(max as f64);
        }
        if r.jitter {
            let h = hash(&[
                &self.x.info.uid,
                &id.to_string(),
                &self.x.events.to_string(),
            ]);
            let unit =
                f64::from(u32::from_le_bytes([h[0], h[1], h[2], h[3]])) / f64::from(u32::MAX);
            ms *= unit;
        }
        ms.clamp(0.0, 3.2e10) as u64
    }

    fn propagate(&mut self, id: u32, e: WorkflowError) {
        let Some(f) = self.x.frames.get(&id) else {
            return;
        };
        let (role, parent, previous) = (f.role, f.parent, f.previous);
        let Some(parent) = parent else {
            return self.finish(Status::Failed, Value::Null, Some(e));
        };
        if let Role::Item(i) = role {
            let data = self.iteration(Some(parent), i);
            self.event(id, "IterationFailed", data);
        }
        if role == Role::Try {
            self.collapse(id);
        } else {
            self.cancel_children(id);
            self.x.frames.remove(&id);
            if let Some(p) = self.x.frames.get_mut(&parent) {
                p.previous = previous;
            }
        }
        if matches!(role, Role::Branch(_) | Role::Item(_)) {
            self.cancel_children(parent);
            let data = json!({ "error": e.error, "cause": e.cause });
            self.event(parent, "BranchesFailed", data);
        }
        self.fail(parent, e);
    }

    fn task_due(&mut self, id: u32, t: &TaskState) {
        let beat = t.beat_by_ms.is_some_and(|d| d <= self.now);
        if beat || t.deadline_ms.is_some_and(|d| d <= self.now) {
            let e = self.inner.dialect.timeout_error(beat);
            let task = self.scheduled(id);
            self.event(
                id,
                "TaskTimedOut",
                json!({ "task": task, "error": e.error, "cause": e.cause }),
            );
            return self.fail(id, e);
        }
        let Some(f) = self.x.frames.get(&id) else {
            return;
        };
        let Some(task) = self.task_of(f).cloned() else {
            return;
        };
        let ctx = TaskCtx {
            sandbox: self.sb.clone(),
            exec: self.x.info.clone(),
            step: f.step.clone(),
            token: t.token.clone(),
        };
        let (stage, value, poll) = match &t.stage {
            Stage::Start | Stage::Running { .. } => {
                if matches!(t.stage, Stage::Start) {
                    self.event(id, "TaskStarted", json!({ "task": task }));
                }
                (Stage::Running { early: None }, t.input.clone(), false)
            }
            Stage::Poll { state, .. } | Stage::Polling { state } => (
                Stage::Polling {
                    state: state.clone(),
                },
                state.clone(),
                true,
            ),
            Stage::Callback => return,
        };
        if let Some(Phase::Task(s)) = self.x.frames.get_mut(&id).map(|f| &mut f.phase) {
            s.stage = stage;
        }
        lock(&self.inner.live).insert((self.sb.clone(), self.x.info.uid.clone(), id));
        self.spawns.push(Spawn {
            frame: id,
            task,
            ctx,
            value,
            poll,
        });
    }

    fn scheduled(&self, id: u32) -> Value {
        self.x
            .frames
            .get(&id)
            .and_then(|f| self.task_of(f))
            .cloned()
            .unwrap_or(Value::Null)
    }

    /// A runner answered.
    fn outcome(&mut self, id: u32, token: &str, poll: bool, outcome: TaskPoll) {
        if self.x.status != Status::Running {
            return;
        }
        let Some(Phase::Task(t)) = self.x.frames.get(&id).map(|f| &f.phase) else {
            return;
        };
        if t.token != token {
            return;
        }
        let early = match &t.stage {
            Stage::Running { early } => early.clone(),
            _ => None,
        };
        self.share(id, true);
        match outcome {
            TaskPoll::Done(r) => self.task_done(id, r),
            TaskPoll::Again { state, .. } if too_deep(&state) => {
                let e = self.inner.dialect.limit_error("nesting");
                self.task_done(id, Err(e));
            }
            TaskPoll::Again { after_ms, state } => {
                let at_ms = after(self.now, after_ms);
                if !poll {
                    let data = json!({ "task": self.scheduled(id), "output": state });
                    self.event(id, "TaskSubmitted", data);
                }
                if let Some(Phase::Task(s)) = self.x.frames.get_mut(&id).map(|f| &mut f.phase) {
                    s.stage = Stage::Poll { at_ms, state };
                }
            }
            TaskPoll::Await { submitted } => {
                if let Some(output) = submitted.filter(|v| !too_deep(v)) {
                    let data = json!({ "task": self.scheduled(id), "output": output });
                    self.event(id, "TaskSubmitted", data);
                }
                let now = self.now;
                if let Some(Phase::Task(s)) = self.x.frames.get_mut(&id).map(|f| &mut f.phase) {
                    s.stage = Stage::Callback;
                    s.beat_by_ms = s.heartbeat_ms.map(|h| after(now, h));
                }
                if let Some(r) = early {
                    self.task_done(id, r);
                }
            }
        }
        self.share(id, false);
    }

    fn task_done(&mut self, id: u32, result: Result<Value, WorkflowError>) {
        let task = self.scheduled(id);
        let result = result.and_then(|v| {
            self.shallow(&v)?;
            match size(&v) > self.inner.limits.payload {
                true => Err(self.inner.dialect.limit_error("payload")),
                false => Ok(v),
            }
        });
        match result {
            Ok(v) => {
                self.event(id, "TaskSucceeded", json!({ "task": task, "output": v }));
                if let Err(e) = self.done_with(id, v) {
                    self.fail(id, e);
                }
            }
            Err(e) => {
                let data = json!({ "task": task, "error": e.error, "cause": e.cause });
                self.event(id, "TaskFailed", data);
                self.fail(id, e);
            }
        }
    }
}

fn f_previous(x: &Execution, id: u32) -> u64 {
    x.frames.get(&id).map_or(0, |f| f.previous)
}

fn gone() -> WorkflowError {
    WorkflowError::fatal("States.Runtime", "MCLE: the running step no longer exists")
}
