#![allow(clippy::unwrap_used, clippy::expect_used)]

use mcle_engine_stack::*;
use mcle_sdk::{CloudId, Host, Principal, SandboxId, Scope};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Default)]
struct World {
    /// Every call, as `create a`, `update a`, `delete a-0`.
    log: Mutex<Vec<String>>,
    /// Calls that fail, in the form of the log.
    failing: Mutex<BTreeSet<String>>,
    /// Physical ids that exist.
    live: Mutex<BTreeSet<String>>,
    /// While set, creations of resources with a `wait` property keep waiting.
    hold: Mutex<bool>,
}

impl World {
    fn run(&self, call: String) -> Result<(), StackError> {
        let mut log = self.log.lock().unwrap();
        log.push(call.clone());
        let nth = format!("{call}#{}", log.iter().filter(|c| **c == call).count());
        let failing = self.failing.lock().unwrap();
        match failing.contains(&call) || failing.contains(&nth) {
            true => Err(StackError::new(format!("{call} failed"))),
            false => Ok(()),
        }
    }
    fn fail(&self, calls: &[&str]) {
        *self.failing.lock().unwrap() = calls.iter().map(|c| c.to_string()).collect();
    }
    fn take_log(&self) -> Vec<String> {
        std::mem::take(&mut self.log.lock().unwrap())
    }
    fn live(&self) -> Vec<String> {
        self.live.lock().unwrap().iter().cloned().collect()
    }
}

struct Thing(Arc<World>);

fn physical(cx: &StackCx, props: &Value) -> Physical {
    let id = format!(
        "{}-{}",
        cx.logical_id,
        props["name"].as_str().unwrap_or("x")
    );
    Physical {
        attributes: json!({"Name": id}),
        id,
        data: Value::Null,
    }
}

#[async_trait::async_trait]
impl ResourceProvider for Thing {
    fn validate(&self, props: &Value) -> Result<(), StackError> {
        match props.as_object().and_then(|o| o.get("bogus")) {
            Some(_) => Err(StackError::new("unsupported property bogus")),
            None => Ok(()),
        }
    }
    fn impact(&self, old: &Value, new: &Value) -> Impact {
        if old == new {
            Impact::NoChange
        } else if old["name"] != new["name"] {
            Impact::Replace
        } else {
            Impact::InPlace
        }
    }
    async fn create(&self, cx: &StackCx, props: Value) -> Result<Progress, StackError> {
        self.0.run(format!("create {}", cx.logical_id))?;
        let p = physical(cx, &props);
        self.0.live.lock().unwrap().insert(p.id.clone());
        if props["wait"] == json!(true) {
            return Ok(Progress::Wait {
                after: Duration::from_millis(1),
                state: serde_json::to_value(&p).unwrap(),
                physical: Some(Box::new(p)),
            });
        }
        Ok(Progress::Done(p))
    }
    async fn update(
        &self,
        cx: &StackCx,
        current: &Physical,
        _old: Value,
        _props: Value,
    ) -> Result<Progress, StackError> {
        self.0.run(format!("update {}", cx.logical_id))?;
        Ok(Progress::Done(current.clone()))
    }
    async fn delete(
        &self,
        _cx: &StackCx,
        current: &Physical,
        _props: Value,
    ) -> Result<Progress, StackError> {
        self.0.run(format!("delete {}", current.id))?;
        self.0.live.lock().unwrap().remove(&current.id);
        Ok(Progress::Done(current.clone()))
    }
    async fn resume(&self, cx: &StackCx, state: Value) -> Result<Progress, StackError> {
        if *self.0.hold.lock().unwrap() {
            return Ok(Progress::Wait {
                after: Duration::from_millis(2),
                state,
                physical: None,
            });
        }
        self.0.run(format!("ready {}", cx.logical_id))?;
        Ok(Progress::Done(serde_json::from_value(state).unwrap()))
    }
}

/// `{"resources": {id: {"props", "deps", "deletion", "type"}}, "outputs": {key: {"of", "export"}},
/// "imports": [..]}`; the string `ref:id` resolves to a physical id.
struct Doc(Value);

fn resolve(v: &Value, done: &BTreeMap<String, Physical>) -> Result<Value, StackError> {
    Ok(match v {
        Value::String(s) => match s.strip_prefix("ref:") {
            Some(id) => Value::String(
                done.get(id)
                    .ok_or_else(|| StackError::new(format!("{id} does not exist")))?
                    .id
                    .clone(),
            ),
            None => v.clone(),
        },
        Value::Object(o) => Value::Object(
            o.iter()
                .map(|(k, v)| Ok((k.clone(), resolve(v, done)?)))
                .collect::<Result<_, StackError>>()?,
        ),
        _ => v.clone(),
    })
}

#[async_trait::async_trait]
impl Template for Doc {
    fn resources(&self) -> Vec<ResourceDecl> {
        let policy = |v: &Value| match v.as_str() {
            Some("Retain") => DeletionPolicy::Retain,
            Some("RetainExceptOnCreate") => DeletionPolicy::RetainExceptOnCreate,
            _ => DeletionPolicy::Delete,
        };
        self.0["resources"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(id, r)| ResourceDecl {
                logical_id: id.clone(),
                type_name: r["type"].as_str().unwrap_or("Thing").into(),
                properties: r["props"].clone(),
                depends_on: r["deps"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|d| d.as_str().unwrap().into())
                    .collect(),
                deletion: policy(&r["deletion"]),
                update_replace: policy(&r["replace"]),
            })
            .collect()
    }
    fn resolve(&self, v: &Value, done: &BTreeMap<String, Physical>) -> Result<Value, StackError> {
        resolve(v, done)
    }
    fn outputs(&self, done: &BTreeMap<String, Physical>) -> Result<Vec<Output>, StackError> {
        self.0["outputs"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(k, o)| {
                Ok(Output {
                    key: k.clone(),
                    value: resolve(&o["of"], done)?,
                    export: o["export"].as_str().map(str::to_string),
                    description: None,
                })
            })
            .collect()
    }
    fn imports(&self) -> Vec<String> {
        serde_json::from_value(self.0["imports"].clone()).unwrap_or_default()
    }
}

struct Docs;

impl Loader for Docs {
    fn stack_type(&self) -> &'static str {
        "Stack"
    }
    fn load(&self, _: &SandboxId, s: &Stack) -> Result<Arc<dyn Template>, StackError> {
        Ok(Arc::new(Doc(s.source.clone())))
    }
}

struct Rig {
    host: Host,
    world: Arc<World>,
    engine: Arc<StackEngine>,
    sb: SandboxId,
}

fn engine(host: &Host, world: &Arc<World>) -> Arc<StackEngine> {
    let engine = StackEngine::new(host, CloudId::AWS, "test", Arc::new(Docs));
    engine.register("Thing", Arc::new(Thing(world.clone())));
    engine
}

fn rig() -> Rig {
    let host = mcle_core::build_host(&Default::default()).unwrap();
    let world = Arc::new(World::default());
    Rig {
        engine: engine(&host, &world),
        host,
        world,
        sb: SandboxId::default(),
    }
}

fn scope() -> Scope {
    Scope::Aws {
        account: "1".into(),
        region: "r".into(),
    }
}

fn new(name: &str, source: Value) -> NewStack {
    NewStack {
        id: format!("stack/{name}"),
        name: name.into(),
        scope: scope(),
        source,
        extra: Value::Null,
        settings: Value::Null,
        principal: Principal::anonymous(),
        depth: 0,
    }
}

fn up(source: Value) -> Update {
    Update {
        source,
        extra: Value::Null,
        principal: Principal::anonymous(),
        depth: 0,
        on_failure: OnFailure::Rollback,
    }
}

impl Rig {
    async fn settled(&self, name: &str) -> Stack {
        tokio::time::timeout(
            Duration::from_secs(5),
            self.engine.wait(&self.sb, &format!("stack/{name}")),
        )
        .await
        .expect("settles")
        .unwrap()
    }
    async fn create(&self, name: &str, source: Value) -> Stack {
        self.engine
            .create(&self.sb, new(name, source), OnFailure::Rollback)
            .unwrap();
        self.settled(name).await
    }
    async fn update(&self, name: &str, source: Value) -> Stack {
        self.engine
            .update(&self.sb, &format!("stack/{name}"), up(source))
            .unwrap();
        self.settled(name).await
    }
    async fn delete(&self, name: &str, retain: &[&str]) -> Stack {
        self.engine
            .delete(
                &self.sb,
                &format!("stack/{name}"),
                Principal::anonymous(),
                0,
                retain.iter().map(|s| s.to_string()).collect(),
            )
            .unwrap();
        self.settled(name).await
    }
    fn statuses(&self, name: &str) -> Vec<String> {
        self.engine
            .events(&self.sb, &format!("stack/{name}"))
            .into_iter()
            .filter(|e| e.type_name == "Stack")
            .map(|e| e.status)
            .collect()
    }
}

/// `a` then `b` then `c`, each naming the one before.
fn chain(a: &str, b: &str, c: &str) -> Value {
    json!({"resources": {
        "a": {"props": {"name": a}},
        "b": {"props": {"name": b, "of": "ref:a"}, "deps": ["a"]},
        "c": {"props": {"name": c, "of": "ref:b"}, "deps": ["b"]},
    }, "outputs": {"Last": {"of": "ref:c"}}})
}

#[tokio::test]
async fn creates_in_dependency_order_and_deletes_in_reverse() {
    let r = rig();
    let s = r.create("s", chain("1", "1", "1")).await;
    assert_eq!(s.status, StackStatus::CreateComplete);
    assert_eq!(s.outputs[0].value, "c-1");
    assert_eq!(r.world.take_log(), ["create a", "create b", "create c"]);
    let s = r.delete("s", &[]).await;
    assert_eq!(s.status, StackStatus::DeleteComplete);
    assert_eq!(
        r.world.take_log(),
        ["delete c-1", "delete b-1", "delete a-1"]
    );
    assert!(r.world.live().is_empty());
    assert!(r.engine.find(&r.sb, &scope(), "s").is_none());
}

#[tokio::test]
async fn bad_input_creates_nothing() {
    let r = rig();
    for source in [
        json!({"resources": {"a": {}, "b": {"type": "Nope"}, "c": {"type": "Other"}}}),
        json!({"resources": {"a": {}, "b": {"props": {"bogus": 1}}}}),
        json!({"resources": {"a": {"deps": ["b"]}, "b": {"deps": ["a"]}, "c": {}}}),
        json!({"resources": {"a": {"deps": ["zz"]}}}),
        json!({"resources": {"a": {"deps": ["a"]}}}),
    ] {
        let e = r
            .engine
            .create(&r.sb, new("s", source), OnFailure::Rollback)
            .unwrap_err();
        assert!(!e.message.is_empty());
    }
    assert!(r.world.take_log().is_empty());
    assert!(r.engine.list(&r.sb).is_empty());
}

#[tokio::test]
async fn a_failed_create_rolls_back_from_any_step() {
    for step in ["a", "b", "c"] {
        let r = rig();
        r.world.fail(&[&format!("create {step}")]);
        let s = r.create("s", chain("1", "1", "1")).await;
        assert_eq!(s.status, StackStatus::RollbackComplete, "{step}");
        assert!(r.world.live().is_empty(), "{step}");
        assert!(r.statuses("s").contains(&"ROLLBACK_IN_PROGRESS".into()));
        assert!(s.resources.values().all(|x| x.physical.is_none()));
    }
}

#[tokio::test]
async fn on_failure_keep_and_delete() {
    let r = rig();
    r.world.fail(&["create b"]);
    r.engine
        .create(&r.sb, new("keep", chain("1", "1", "1")), OnFailure::Keep)
        .unwrap();
    assert_eq!(r.settled("keep").await.status, StackStatus::CreateFailed);
    assert_eq!(r.world.live(), ["a-1"]);
    r.engine
        .create(&r.sb, new("gone", chain("2", "2", "2")), OnFailure::Delete)
        .unwrap();
    assert_eq!(r.settled("gone").await.status, StackStatus::DeleteComplete);
}

#[tokio::test]
async fn replacement_creates_before_deleting() {
    let r = rig();
    r.create("s", chain("1", "1", "1")).await;
    r.world.take_log();
    let s = r.update("s", chain("2", "1", "1")).await;
    assert_eq!(s.status, StackStatus::UpdateComplete);
    // The new `a` changes what `b` sees, which updates it; `b` keeps its id so `c` is left.
    assert_eq!(r.world.take_log(), ["create a", "update b", "delete a-1"]);
    assert_eq!(r.world.live(), ["a-2", "b-1", "c-1"]);
    assert_eq!(s.resources["a"].generation, 1);
}

#[tokio::test]
async fn a_failed_update_is_undone_from_any_step() {
    // a is replaced, b updated in place, c replaced, d added, e removed.
    let before = json!({"resources": {
        "a": {"props": {"name": "1"}},
        "b": {"props": {"name": "1", "v": 1}, "deps": ["a"]},
        "c": {"props": {"name": "1"}, "deps": ["b"]},
        "e": {"props": {"name": "1"}},
    }});
    let after = json!({"resources": {
        "a": {"props": {"name": "2"}},
        "b": {"props": {"name": "1", "v": 2}, "deps": ["a"]},
        "c": {"props": {"name": "2"}, "deps": ["b"]},
        "d": {"props": {"name": "1"}, "deps": ["c"]},
    }});
    for step in ["create a", "update b", "create c", "create d"] {
        let r = rig();
        r.create("s", before.clone()).await;
        // Restoring `b` updates it again, which must succeed.
        r.world.fail(&[&format!("{step}#1")]);
        r.world.take_log();
        r.engine
            .update(&r.sb, "stack/s", up(after.clone()))
            .unwrap();
        let s = r.settled("s").await;
        assert_eq!(s.status, StackStatus::UpdateRollbackComplete, "{step}");
        assert_eq!(r.world.live(), ["a-1", "b-1", "c-1", "e-1"], "{step}");
        assert_eq!(s.source, before);
        // The stack can be updated again.
        r.world.fail(&[]);
        let s = r.update("s", after.clone()).await;
        assert_eq!(s.status, StackStatus::UpdateComplete, "{step}");
        assert_eq!(r.world.live(), ["a-2", "b-1", "c-2", "d-1"], "{step}");
    }
}

#[tokio::test]
async fn a_failed_rollback_can_be_continued() {
    let r = rig();
    r.create("s", chain("1", "1", "1")).await;
    // `b` and `c` update in place; `c` fails, then so does restoring `b`.
    let mut after = chain("1", "1", "1");
    after["resources"]["b"]["props"]["v"] = json!(1);
    after["resources"]["c"]["props"]["v"] = json!(1);
    r.world.take_log();
    r.world.fail(&["update c#1", "update b#2"]);
    r.engine.update(&r.sb, "stack/s", up(after)).unwrap();
    let s = r.settled("s").await;
    assert_eq!(s.status, StackStatus::UpdateRollbackFailed);
    assert!(r
        .engine
        .update(&r.sb, "stack/s", up(chain("1", "1", "1")))
        .is_err());
    r.world.fail(&[]);
    r.engine
        .continue_rollback(&r.sb, "stack/s", Principal::anonymous(), 0, &[])
        .unwrap();
    assert_eq!(
        r.settled("s").await.status,
        StackStatus::UpdateRollbackComplete
    );
}

#[tokio::test]
async fn delete_failure_retain_and_policies() {
    let r = rig();
    r.create("s", chain("1", "1", "1")).await;
    r.world.fail(&["delete b-1"]);
    let s = r.delete("s", &[]).await;
    assert_eq!(s.status, StackStatus::DeleteFailed);
    // `a` is still needed by `b`.
    assert_eq!(r.world.live(), ["a-1", "b-1"]);
    let s = r.delete("s", &["b"]).await;
    assert_eq!(s.status, StackStatus::DeleteComplete);
    assert_eq!(r.world.live(), ["b-1"]);

    let kept = json!({"resources": {
        "k": {"props": {"name": "1"}, "deletion": "Retain", "replace": "Retain"},
        "x": {"props": {"name": "1"}, "deletion": "RetainExceptOnCreate"},
        "z": {"props": {"name": "1"}, "deps": ["k", "x"]},
    }});
    r.world.fail(&["create z"]);
    let s = r.create("p", kept.clone()).await;
    assert_eq!(s.status, StackStatus::RollbackComplete);
    assert_eq!(r.world.live(), ["b-1", "k-1"]);
    r.world.fail(&[]);
    r.create("q", kept.clone()).await;
    let mut renamed = kept;
    renamed["resources"]["k"]["props"]["name"] = json!("2");
    r.update("q", renamed).await;
    r.delete("q", &[]).await;
    assert_eq!(r.world.live(), ["b-1", "k-1", "k-2", "x-1"]);
}

#[tokio::test]
async fn change_sets_preview_and_go_stale() {
    let r = rig();
    let s = r.create("s", chain("1", "1", "1")).await;
    r.world.take_log();
    let mut next = chain("2", "1", "1");
    next["resources"]["d"] = json!({"props": {}});
    next["resources"].as_object_mut().unwrap().remove("c");
    next["outputs"] = json!({});
    let changes = r.engine.plan(&r.sb, &s, &next, &Value::Null).unwrap();
    let got: Vec<_> = changes
        .iter()
        .map(|c| (c.logical_id.as_str(), c.action, c.replacement))
        .collect();
    assert_eq!(
        got,
        [
            ("a", ChangeAction::Modify, Some(Some(true))),
            ("b", ChangeAction::Modify, Some(None)),
            ("d", ChangeAction::Add, None),
            ("c", ChangeAction::Remove, None),
        ]
    );
    assert!(r.world.take_log().is_empty());
    assert!(r
        .engine
        .plan(&r.sb, &s, &chain("1", "1", "1"), &Value::Null)
        .unwrap()
        .is_empty());
    let set = ChangeSet {
        id: "cs".into(),
        stack_id: s.id.clone(),
        revision: s.revision,
        source: next,
        changes,
        ..Default::default()
    };
    r.engine.save_change_set(&r.sb, &set).unwrap();
    r.update("s", chain("1", "1", "1")).await;
    let e = r
        .engine
        .execute_change_set(&r.sb, &set, Principal::anonymous(), 0, OnFailure::Rollback)
        .unwrap_err();
    assert_eq!(e.code, "InvalidChangeSetStatus");
}

#[tokio::test]
async fn exports_are_unique_and_protected() {
    let r = rig();
    let exporting = |name: &str| {
        json!({"resources": {"a": {"props": {"name": name}}},
               "outputs": {"O": {"of": "ref:a", "export": "shared"}}})
    };
    r.create("one", exporting("1")).await;
    assert_eq!(
        r.create("two", exporting("2")).await.status,
        StackStatus::RollbackComplete
    );
    let user = json!({"resources": {"u": {}}, "imports": ["shared"]});
    r.create("user", user).await;
    assert!(r
        .engine
        .delete(&r.sb, "stack/one", Principal::anonymous(), 0, vec![])
        .is_err());
    let s = r.update("one", exporting("9")).await;
    assert_eq!(s.status, StackStatus::UpdateRollbackComplete);
    r.delete("user", &[]).await;
    assert_eq!(
        r.delete("one", &[]).await.status,
        StackStatus::DeleteComplete
    );
}

#[tokio::test]
async fn a_wait_survives_export_and_import() {
    let r = rig();
    *r.world.hold.lock().unwrap() = true;
    let source = json!({"resources": {
        "a": {"props": {"name": "1", "wait": true}},
        "b": {"props": {"name": "1"}, "deps": ["a"]},
    }});
    r.engine
        .create(&r.sb, new("s", source), OnFailure::Rollback)
        .unwrap();
    while r.engine.get(&r.sb, "stack/s").unwrap().resources["a"]
        .pending
        .is_none()
    {
        tokio::task::yield_now().await;
    }
    let snapshot = r.host.state.export();

    // A second process over the imported state.
    let host = mcle_core::build_host(&Default::default()).unwrap();
    host.state.import(snapshot);
    let world = Arc::new(World::default());
    let second = engine(&host, &world);
    second.resume_pending(&r.sb);
    let s = second.wait(&r.sb, "stack/s").await.unwrap();
    assert_eq!(s.status, StackStatus::CreateComplete);
    assert_eq!(*world.log.lock().unwrap(), ["ready a", "create b"]);
    // Release the first engine's task.
    r.host.state.reset(None);
}

#[tokio::test]
async fn a_call_lost_in_a_restart_is_issued_again_as_resumed() {
    let r = rig();
    r.create("s", chain("1", "1", "1")).await;
    // Put the stack back mid-create, with `c` issued and unanswered.
    let mut s = r.engine.get(&r.sb, "stack/s").unwrap();
    s.status = StackStatus::CreateInProgress;
    let c = s.resources.get_mut("c").unwrap();
    c.physical = None;
    c.done = false;
    c.issued = true;
    c.action = Some(Action::Create);
    c.desired = c.applied.clone();
    r.host.state.put(
        "stack-stacks",
        &r.sb,
        "test/stack/s",
        serde_json::to_value(&s).unwrap(),
    );
    r.world.take_log();
    r.engine.resume_pending(&r.sb);
    assert_eq!(r.settled("s").await.status, StackStatus::CreateComplete);
    assert_eq!(r.world.take_log(), ["create c"]);
}

#[tokio::test]
async fn cancel_and_delete_during_an_operation() {
    let r = rig();
    r.create("s", chain("1", "1", "1")).await;
    *r.world.hold.lock().unwrap() = true;
    let mut next = chain("1", "1", "1");
    next["resources"]["d"] = json!({"props": {"name": "1", "wait": true}});
    r.engine.update(&r.sb, "stack/s", up(next.clone())).unwrap();
    while r.engine.get(&r.sb, "stack/s").unwrap().resources["d"]
        .physical
        .is_none()
    {
        tokio::task::yield_now().await;
    }
    r.engine.cancel(&r.sb, "stack/s").unwrap();
    let s = r.settled("s").await;
    assert_eq!(s.status, StackStatus::UpdateRollbackComplete);
    assert_eq!(r.world.live(), ["a-1", "b-1", "c-1"]);

    r.engine.update(&r.sb, "stack/s", up(next)).unwrap();
    while r.engine.get(&r.sb, "stack/s").unwrap().resources["d"]
        .physical
        .is_none()
    {
        tokio::task::yield_now().await;
    }
    let s = r.delete("s", &[]).await;
    assert_eq!(s.status, StackStatus::DeleteComplete);
    assert!(r.world.live().is_empty(), "{:?}", r.world.live());
}

/// Looks, while creating, at what the store already says about the resource.
struct Recorded {
    engine: std::sync::Weak<StackEngine>,
    unrecorded: Arc<Mutex<Vec<String>>>,
}

#[async_trait::async_trait]
impl ResourceProvider for Recorded {
    fn validate(&self, _: &Value) -> Result<(), StackError> {
        Ok(())
    }
    fn impact(&self, _: &Value, _: &Value) -> Impact {
        Impact::InPlace
    }
    async fn create(&self, cx: &StackCx, props: Value) -> Result<Progress, StackError> {
        let engine = self.engine.upgrade().unwrap();
        let stored = engine.get(&cx.sandbox, &cx.stack_id).unwrap();
        if !stored.resources[&cx.logical_id].issued {
            self.unrecorded.lock().unwrap().push(cx.logical_id.clone());
        }
        Ok(Progress::Done(physical(cx, &props)))
    }
    async fn update(
        &self,
        _: &StackCx,
        current: &Physical,
        _: Value,
        _: Value,
    ) -> Result<Progress, StackError> {
        Ok(Progress::Done(current.clone()))
    }
    async fn delete(
        &self,
        _: &StackCx,
        current: &Physical,
        _: Value,
    ) -> Result<Progress, StackError> {
        Ok(Progress::Done(current.clone()))
    }
}

/// A state export or restart between a call and the next write must find the call recorded,
/// or repeating it fails on what it made the first time.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_call_is_recorded_as_issued_before_it_is_made() {
    for _ in 0..200 {
        let r = rig();
        let unrecorded = Arc::new(Mutex::new(Vec::new()));
        r.engine.register(
            "Recorded",
            Arc::new(Recorded {
                engine: Arc::downgrade(&r.engine),
                unrecorded: unrecorded.clone(),
            }),
        );
        let thing = json!({"type": "Recorded", "props": {"name": "1"}});
        let s = r
            .create(
                "s",
                json!({"resources": {"a": thing, "b": thing, "c": thing}}),
            )
            .await;
        assert_eq!(s.status, StackStatus::CreateComplete);
        assert_eq!(*unrecorded.lock().unwrap(), Vec::<String>::new());
    }
}

/// A cancel is written beside the run's own writes: it must neither be lost nor take the run's
/// place, whenever it arrives.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_accepted_cancel_always_rolls_back() {
    for i in 0..400u32 {
        let r = rig();
        r.create("s", chain("1", "1", "1")).await;
        let mut next = chain("1", "1", "1");
        next["resources"]["d"] = json!({"props": {"name": "1", "wait": true}});
        r.engine.update(&r.sb, "stack/s", up(next)).unwrap();
        let until = std::time::Instant::now() + Duration::from_micros(u64::from(i % 80) * 100);
        while std::time::Instant::now() < until {
            std::hint::spin_loop();
        }
        let cancelled = r.engine.cancel(&r.sb, "stack/s").is_ok();
        let s = r.settled("s").await;
        if cancelled {
            assert_eq!(s.status, StackStatus::UpdateRollbackComplete, "run {i}");
            assert_eq!(r.world.live(), ["a-1", "b-1", "c-1"], "run {i}");
        }
    }
}

/// The run that ends one operation must not take part in the next, which would make each of its
/// calls twice.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_update_right_after_an_operation_has_one_run() {
    for i in 0..300 {
        let r = rig();
        r.engine
            .create(&r.sb, new("s", chain("1", "1", "1")), OnFailure::Rollback)
            .unwrap();
        while r.engine.get(&r.sb, "stack/s").unwrap().status.in_progress() {
            std::hint::spin_loop();
        }
        r.world.take_log();
        let mut next = chain("1", "1", "1");
        next["resources"]["d"] = json!({"props": {"name": "1", "wait": true}});
        r.engine.update(&r.sb, "stack/s", up(next)).unwrap();
        let s = r.settled("s").await;
        assert_eq!(s.status, StackStatus::UpdateComplete, "run {i}");
        assert_eq!(r.world.take_log(), ["create d", "ready d"], "run {i}");
    }
}

#[tokio::test]
async fn stacks_cannot_multiply_past_the_quota() {
    let r = rig();
    for i in 0..500 {
        r.engine
            .review(&r.sb, new(&format!("s{i}"), Value::Null))
            .unwrap();
    }
    let e = r
        .engine
        .create(
            &r.sb,
            new("more", chain("1", "1", "1")),
            OnFailure::Rollback,
        )
        .unwrap_err();
    assert_eq!(e.code, "LimitExceededException", "{}", e.message);
    assert!(r.world.take_log().is_empty());
}

#[test]
fn values_are_measured_without_recursing_past_the_limit() {
    let mut v = json!("x");
    for _ in 0..100_000 {
        v = Value::Array(vec![v]);
    }
    assert!(mcle_engine_stack::nests_deeper(&v, 64));
    // Dropping a value recurses as deep as it is.
    std::mem::forget(v);
    assert!(!mcle_engine_stack::nests_deeper(&json!({"a": [1]}), 2));
}
