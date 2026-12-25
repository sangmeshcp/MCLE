use crate::graph::Slot;
use crate::model::*;
use crate::provider::{Loader, ResourceProvider, Template};
use mcle_sdk::{CloudId, Host, Principal, SandboxId, Scope, Store};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex, MutexGuard, RwLock};
use time::format_description::well_known::Rfc3339;
use tokio::task::AbortHandle;

const STACKS: &str = "stack-stacks";
const EVENTS: &str = "stack-events";
const CHANGE_SETS: &str = "stack-changesets";

/// Below AWS's default of 2000: each new stack is checked against all the others.
const MAX_STACKS: usize = 500;

pub struct NewStack {
    pub id: String,
    pub name: String,
    pub scope: Scope,
    pub source: Value,
    pub extra: Value,
    pub settings: Value,
    pub principal: Principal,
    pub depth: u8,
}

pub struct Update {
    pub source: Value,
    pub extra: Value,
    pub principal: Principal,
    pub depth: u8,
    pub on_failure: OnFailure,
}

pub struct StackEngine {
    pub(crate) host: Host,
    pub(crate) cloud: CloudId,
    dialect: &'static str,
    pub(crate) loader: Arc<dyn Loader>,
    providers: RwLock<BTreeMap<String, Arc<dyn ResourceProvider>>>,
    /// The run driving each stack, by sandbox and stack id.
    running: Mutex<Runs>,
    runs: std::sync::atomic::AtomicU64,
    /// Serialises every read-then-write of a stack record.
    gate: Mutex<()>,
}

type Runs = HashMap<(SandboxId, String), (u64, AbortHandle)>;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

fn store<T: serde::Serialize + serde::de::DeserializeOwned>(
    host: &Host,
    ns: &'static str,
) -> Store<T> {
    Store::new(host.state.clone(), ns)
}

fn busy(s: &Stack) -> StackError {
    StackError::new(format!(
        "Stack:{} is in {} state and can not be updated.",
        s.id,
        s.status.as_str()
    ))
}

impl StackEngine {
    /// `dialect` keeps one facade's stacks apart from another's.
    pub fn new(
        host: &Host,
        cloud: CloudId,
        dialect: &'static str,
        loader: Arc<dyn Loader>,
    ) -> Arc<Self> {
        Arc::new(StackEngine {
            host: host.clone(),
            cloud,
            dialect,
            loader,
            providers: RwLock::default(),
            running: Mutex::default(),
            runs: Default::default(),
            gate: Mutex::default(),
        })
    }

    pub fn register(&self, type_name: &str, provider: Arc<dyn ResourceProvider>) {
        if let Ok(mut p) = self.providers.write() {
            p.insert(type_name.to_string(), provider);
        }
    }

    /// The provider of a type; a name ending in `*` covers its prefix.
    pub fn provider(&self, type_name: &str) -> Option<Arc<dyn ResourceProvider>> {
        let p = self.providers.read().ok()?;
        p.get(type_name)
            .or_else(|| {
                p.iter()
                    .find(|(k, _)| {
                        k.strip_suffix('*')
                            .is_some_and(|x| type_name.starts_with(x))
                    })
                    .map(|(_, v)| v)
            })
            .cloned()
    }

    pub(crate) fn now(&self) -> String {
        self.host.clock.now().format(&Rfc3339).unwrap_or_default()
    }

    fn key(&self, id: &str) -> String {
        format!("{}/{id}", self.dialect)
    }

    pub fn get(&self, sb: &SandboxId, id: &str) -> Option<Stack> {
        store(&self.host, STACKS).get(sb, &self.key(id))
    }

    pub fn list(&self, sb: &SandboxId) -> Vec<Stack> {
        store(&self.host, STACKS)
            .list(sb, &self.key(""))
            .into_iter()
            .map(|(_, s)| s)
            .collect()
    }

    /// The stack of that name which has not been deleted.
    pub fn find(&self, sb: &SandboxId, scope: &Scope, name: &str) -> Option<Stack> {
        self.list(sb).into_iter().find(|s| {
            s.name == name
                && s.scope.as_ref() == Some(scope)
                && s.status != StackStatus::DeleteComplete
        })
    }

    /// Writes a stack this caller owns; `false` when something else wrote it since.
    pub(crate) fn save(&self, sb: &SandboxId, s: &mut Stack) -> bool {
        let _g = lock(&self.gate);
        self.save_locked(sb, s)
    }

    /// `save` for a caller already holding the gate, as `cancel` does while it writes.
    fn save_locked(&self, sb: &SandboxId, s: &mut Stack) -> bool {
        let stacks: Store<Stack> = store(&self.host, STACKS);
        let key = self.key(&s.id);
        let Some(stored) = stacks.get(sb, &key) else {
            return false;
        };
        if stored.seq != s.seq {
            return false;
        }
        s.seq += 1;
        s.settings = stored.settings;
        s.cancel |= stored.cancel;
        stacks.put(sb, &key, s).is_ok()
    }

    fn put_new(&self, sb: &SandboxId, s: &Stack) -> Result<(), StackError> {
        store(&self.host, STACKS)
            .put(sb, &self.key(&s.id), s)
            .map_err(|e| StackError::new(e.message))
    }

    /// Changes facade settings without disturbing an operation under way.
    pub fn set_settings(&self, sb: &SandboxId, id: &str, settings: Value) {
        let _g = lock(&self.gate);
        if let Some(mut s) = self.get(sb, id) {
            s.settings = settings;
            let _ = self.put_new(sb, &s);
        }
    }

    /// Ends a deployment: `decide` sets the status the run arrived at. No cancel can be
    /// accepted between `decide` seeing whether there was one and that status being stored.
    pub(crate) fn conclude(
        &self,
        sb: &SandboxId,
        s: &mut Stack,
        decide: impl FnOnce(&mut Stack),
    ) -> bool {
        let _g = lock(&self.gate);
        s.cancel |= self.get(sb, &s.id).is_some_and(|x| x.cancel);
        decide(s);
        self.save_locked(sb, s)
    }

    pub(crate) fn event(
        &self,
        sb: &SandboxId,
        s: &mut Stack,
        (logical_id, type_name, physical_id): (&str, &str, &str),
        status: &str,
        reason: &str,
    ) {
        s.events += 1;
        let e = StackEvent {
            id: self.host.ids.uuid().to_string(),
            time: self.now(),
            logical_id: logical_id.into(),
            physical_id: physical_id.into(),
            type_name: type_name.into(),
            status: status.into(),
            reason: reason.into(),
        };
        let key = format!("{}\n{:010}", self.key(&s.id), s.events);
        let _ = store(&self.host, EVENTS).put(sb, &key, &e);
    }

    pub(crate) fn status(
        &self,
        sb: &SandboxId,
        s: &mut Stack,
        status: StackStatus,
        reason: impl Into<String>,
    ) {
        s.status = status;
        s.reason = reason.into();
        let (name, id, reason) = (s.name.clone(), s.id.clone(), s.reason.clone());
        self.event(
            sb,
            s,
            (&name, self.loader.stack_type(), &id),
            &status.as_str(),
            &reason,
        );
    }

    /// Oldest first.
    pub fn events(&self, sb: &SandboxId, id: &str) -> Vec<StackEvent> {
        store(&self.host, EVENTS)
            .list(sb, &format!("{}\n", self.key(id)))
            .into_iter()
            .map(|(_, e)| e)
            .collect()
    }

    /// Exports of live stacks in `scope`: name to value and the exporting stack's id.
    pub fn exports(&self, sb: &SandboxId, scope: &Scope) -> BTreeMap<String, (Value, String)> {
        self.list(sb)
            .into_iter()
            .filter(|s| s.scope.as_ref() == Some(scope) && s.status != StackStatus::DeleteComplete)
            .flat_map(|s| {
                let id = s.id;
                s.outputs
                    .into_iter()
                    .filter_map(move |o| Some((o.export?, (o.value, id.clone()))))
            })
            .collect()
    }

    /// Names of the live stacks that import `export`.
    pub fn importers(&self, sb: &SandboxId, scope: &Scope, export: &str) -> Vec<String> {
        self.list(sb)
            .into_iter()
            .filter(|s| {
                s.scope.as_ref() == Some(scope)
                    && s.status != StackStatus::DeleteComplete
                    && s.imports.iter().any(|i| i == export)
            })
            .map(|s| s.name)
            .collect()
    }

    fn template(&self, sb: &SandboxId, s: &Stack) -> Result<Arc<dyn Template>, StackError> {
        self.loader.load(sb, s)
    }

    /// The declarations of `template`, checked: every type known, every property supported and
    /// the dependencies acyclic. Nothing is created unless this passes.
    pub fn check(&self, template: &dyn Template) -> Result<Vec<ResourceDecl>, StackError> {
        let decls = template.resources();
        let unknown: BTreeSet<&str> = decls
            .iter()
            .filter(|d| self.provider(&d.type_name).is_none())
            .map(|d| d.type_name.as_str())
            .collect();
        if !unknown.is_empty() {
            return Err(StackError::new(format!(
                "Template format error: Unrecognized resource types: [{}]",
                unknown.into_iter().collect::<Vec<_>>().join(", ")
            )));
        }
        for d in &decls {
            if let Some(p) = self.provider(&d.type_name) {
                p.validate(&d.properties).map_err(|e| StackError {
                    message: format!("Resource {}: {}", d.logical_id, e.message),
                    ..e
                })?;
            }
        }
        let ids: BTreeSet<&str> = decls.iter().map(|d| d.logical_id.as_str()).collect();
        for d in &decls {
            if let Some(missing) = d.depends_on.iter().find(|x| !ids.contains(x.as_str())) {
                return Err(StackError::new(format!(
                    "Template format error: Unresolved resource dependencies [{missing}] in the \
                     Resources block of the template"
                )));
            }
        }
        let mut done: BTreeSet<&str> = BTreeSet::new();
        loop {
            let ready: Vec<&str> = decls
                .iter()
                .filter(|d| !done.contains(d.logical_id.as_str()))
                .filter(|d| d.depends_on.iter().all(|x| done.contains(x.as_str())))
                .map(|d| d.logical_id.as_str())
                .collect();
            if ready.is_empty() {
                break;
            }
            done.extend(ready);
        }
        let stuck: Vec<&str> = ids.difference(&done).copied().collect();
        if !stuck.is_empty() {
            return Err(StackError::new(format!(
                "Circular dependency between resources: [{}]",
                stuck.join(", ")
            )));
        }
        Ok(decls)
    }

    /// What deploying `source` would do to `current`, computed without calling anything.
    pub fn plan(
        &self,
        sb: &SandboxId,
        current: &Stack,
        source: &Value,
        extra: &Value,
    ) -> Result<Vec<Change>, StackError> {
        let mut next = current.clone();
        next.source = source.clone();
        next.extra = extra.clone();
        let template = self.template(sb, &next)?;
        let decls = self.check(&*template)?;
        let physicals: BTreeMap<String, Physical> = current
            .resources
            .iter()
            .filter_map(|(k, r)| Some((k.clone(), r.physical.clone()?)))
            .collect();
        let mut changes = Vec::new();
        let mut moved: BTreeSet<String> = BTreeSet::new();
        let mut left: Vec<&ResourceDecl> = decls.iter().collect();
        while !left.is_empty() {
            let i = left
                .iter()
                .position(|d| {
                    d.depends_on
                        .iter()
                        .all(|x| !left.iter().any(|o| &o.logical_id == x))
                })
                .unwrap_or(0);
            let d = left.remove(i);
            let cur = current
                .resources
                .get(&d.logical_id)
                .filter(|r| r.physical.is_some());
            let change = |action, replacement| Change {
                action,
                logical_id: d.logical_id.clone(),
                physical_id: cur.and_then(|r| r.physical.as_ref()).map(|p| p.id.clone()),
                type_name: d.type_name.clone(),
                replacement,
                properties: Vec::new(),
            };
            let Some(cur) = cur else {
                moved.insert(d.logical_id.clone());
                changes.push(change(ChangeAction::Add, None));
                continue;
            };
            if cur.decl.type_name != d.type_name {
                moved.insert(d.logical_id.clone());
                changes.push(change(ChangeAction::Modify, Some(Some(true))));
                continue;
            }
            let Some(provider) = self.provider(&d.type_name) else {
                continue;
            };
            // A reference to a resource that gets a new id has no value yet.
            let follows = template.references(d).iter().any(|x| moved.contains(x));
            let resolved = template.resolve(&d.properties, &physicals);
            let policy =
                cur.decl.deletion != d.deletion || cur.decl.update_replace != d.update_replace;
            let properties = match &resolved {
                Ok(v) if !follows => changed(&cur.applied, v)
                    .map(|k| {
                        let mut one = cur.applied.clone();
                        if let Some(o) = one.as_object_mut() {
                            match v.get(&k) {
                                Some(x) => o.insert(k.clone(), x.clone()),
                                None => o.remove(&k),
                            };
                        }
                        let replaces = provider.impact(&cur.applied, &one) == Impact::Replace;
                        (k, Some(replaces))
                    })
                    .collect::<Vec<_>>(),
                // What is written differently, or names a resource that gets a new id.
                _ => {
                    let written = d.properties.as_object().into_iter().flatten();
                    let new_ids = |v: &Value| {
                        let text = v.to_string();
                        moved.iter().any(|m| text.contains(m.as_str()))
                    };
                    written
                        .filter(|(k, v)| {
                            cur.decl.properties.get(k.as_str()) != Some(v) || new_ids(v)
                        })
                        .map(|(k, _)| (k.clone(), None))
                        .collect()
                }
            };
            let replacement = match resolved {
                Ok(v) if !follows => match provider.impact(&cur.applied, &v) {
                    _ if v == cur.applied => (policy).then_some(Some(false)),
                    Impact::NoChange => (policy).then_some(Some(false)),
                    Impact::InPlace => Some(Some(false)),
                    Impact::Replace => Some(Some(true)),
                },
                _ if !follows && cur.decl.properties == d.properties => {
                    policy.then_some(Some(false))
                }
                _ => Some(None),
            };
            if let Some(r) = replacement {
                if r != Some(false) {
                    moved.insert(d.logical_id.clone());
                }
                changes.push(Change {
                    properties,
                    ..change(ChangeAction::Modify, Some(r))
                });
            }
        }
        for (id, r) in &current.resources {
            if r.physical.is_some() && !decls.iter().any(|d| &d.logical_id == id) {
                changes.push(Change {
                    action: ChangeAction::Remove,
                    logical_id: id.clone(),
                    physical_id: r.physical.as_ref().map(|p| p.id.clone()),
                    type_name: r.decl.type_name.clone(),
                    replacement: None,
                    properties: Vec::new(),
                });
            }
        }
        Ok(changes)
    }

    fn blank(&self, new: NewStack) -> Stack {
        Stack {
            id: new.id,
            name: new.name,
            scope: Some(new.scope),
            source: new.source,
            extra: new.extra,
            settings: new.settings,
            principal: new.principal,
            depth: new.depth,
            created: self.now(),
            ..Default::default()
        }
    }

    fn name_free(&self, sb: &SandboxId, scope: &Scope, name: &str) -> Result<(), StackError> {
        // Without a quota, stacks that nest or create stacks could multiply without end.
        let live = |s: &Stack| s.status != StackStatus::DeleteComplete;
        if self.list(sb).iter().filter(|s| live(s)).count() >= MAX_STACKS {
            return Err(
                StackError::new(format!("Limit of {MAX_STACKS} stacks exceeded"))
                    .with_code("LimitExceededException"),
            );
        }
        match self.find(sb, scope, name) {
            Some(_) => Err(StackError::new(format!("Stack [{name}] already exists"))
                .with_code("AlreadyExistsException")),
            None => Ok(()),
        }
    }

    /// A stack that exists only to hold the change sets of its first deployment.
    pub fn review(&self, sb: &SandboxId, new: NewStack) -> Result<Stack, StackError> {
        let _g = lock(&self.gate);
        self.name_free(sb, &new.scope, &new.name)?;
        let mut s = self.blank(new);
        s.source = Value::Null;
        self.put_new(sb, &s)?;
        self.status(sb, &mut s, StackStatus::ReviewInProgress, "User Initiated");
        self.put_new(sb, &s)?;
        Ok(s)
    }

    pub fn create(
        self: &Arc<Self>,
        sb: &SandboxId,
        new: NewStack,
        on_failure: OnFailure,
    ) -> Result<Stack, StackError> {
        let g = lock(&self.gate);
        self.name_free(sb, &new.scope, &new.name)?;
        let mut s = self.blank(new);
        let template = self.template(sb, &s)?;
        let decls = self.check(&*template)?;
        self.put_new(sb, &s)?;
        s.on_failure = Some(on_failure);
        self.begin_deploy(&mut s, decls, &*template);
        s.revision = 1;
        self.status(sb, &mut s, StackStatus::CreateInProgress, "User Initiated");
        s.seq += 1;
        self.put_new(sb, &s)?;
        drop(g);
        self.spawn(sb, &s.id, s.seq);
        Ok(s)
    }

    fn begin_deploy(&self, s: &mut Stack, decls: Vec<ResourceDecl>, template: &dyn Template) {
        for d in decls {
            let r = s.resources.entry(d.logical_id.clone()).or_default();
            // A resource left behind by a failed create holds no usable state.
            r.decl = d;
            r.reset_call();
        }
        s.imports = template.imports();
        s.cancel = false;
        s.retain.clear();
    }

    pub fn update(
        self: &Arc<Self>,
        sb: &SandboxId,
        id: &str,
        update: Update,
    ) -> Result<Stack, StackError> {
        use StackStatus::*;
        let g = lock(&self.gate);
        let mut s = self.require(sb, id)?;
        let first = s.status == ReviewInProgress;
        if !first
            && !matches!(
                s.status,
                CreateComplete
                    | CreateFailed
                    | UpdateComplete
                    | UpdateFailed
                    | UpdateRollbackComplete
            )
        {
            return Err(busy(&s));
        }
        let previous = (!first).then(|| Snapshot {
            source: s.source.clone(),
            resources: s
                .resources
                .iter()
                .filter(|(_, r)| r.physical.is_some())
                .map(|(k, r)| (k.clone(), r.clone()))
                .collect(),
            outputs: s.outputs.clone(),
            imports: s.imports.clone(),
            extra: s.extra.clone(),
        });
        s.source = update.source;
        s.extra = update.extra;
        let template = self.template(sb, &s)?;
        let decls = self.check(&*template)?;
        // A removed resource stays until the update has succeeded.
        s.resources
            .retain(|k, r| r.physical.is_some() || decls.iter().any(|d| &d.logical_id == k));
        for r in s.resources.values_mut() {
            r.reset_call();
        }
        s.previous = previous;
        s.principal = update.principal;
        s.depth = update.depth;
        s.on_failure = Some(update.on_failure);
        self.begin_deploy(&mut s, decls, &*template);
        s.revision += 1;
        s.updated = Some(self.now());
        let status = if first {
            CreateInProgress
        } else {
            UpdateInProgress
        };
        self.status(sb, &mut s, status, "User Initiated");
        s.seq += 1;
        self.put_new(sb, &s)?;
        drop(g);
        self.spawn(sb, id, s.seq);
        Ok(s)
    }

    fn require(&self, sb: &SandboxId, id: &str) -> Result<Stack, StackError> {
        self.get(sb, id)
            .ok_or_else(|| StackError::new(format!("Stack with id {id} does not exist")))
    }

    /// Deletes a stack's resources, except those named in `retain` and those whose policy
    /// keeps them. An operation under way is abandoned.
    pub fn delete(
        self: &Arc<Self>,
        sb: &SandboxId,
        id: &str,
        principal: Principal,
        depth: u8,
        retain: Vec<String>,
    ) -> Result<(), StackError> {
        use StackStatus::*;
        let g = lock(&self.gate);
        let mut s = self.require(sb, id)?;
        if matches!(s.status, DeleteComplete | DeleteInProgress) {
            return Ok(());
        }
        if !retain.is_empty() && s.status != DeleteFailed {
            return Err(StackError::new(format!(
                "Invalid operation on stack in {} state: resources can be retained only after a \
                 delete failed",
                s.status.as_str()
            )));
        }
        if let Some(scope) = &s.scope {
            for o in &s.outputs {
                let Some(export) = &o.export else { continue };
                let users = self.importers(sb, scope, export);
                if !users.is_empty() {
                    return Err(StackError::new(format!(
                        "Export {export} cannot be deleted as it is in use by {}",
                        users.join(", ")
                    )));
                }
            }
        }
        s.principal = principal;
        s.depth = depth;
        s.on_failure = None;
        s.revision += 1;
        s.cancel = false;
        s.retain = retain;
        self.enter_teardown(&mut s);
        self.status(sb, &mut s, DeleteInProgress, "User Initiated");
        s.seq += 1;
        self.put_new(sb, &s)?;
        drop(g);
        self.spawn(sb, id, s.seq);
        Ok(())
    }

    /// Retries a failed rollback; resources in `skip` are taken to be rolled back already.
    pub fn continue_rollback(
        self: &Arc<Self>,
        sb: &SandboxId,
        id: &str,
        principal: Principal,
        depth: u8,
        skip: &[String],
    ) -> Result<(), StackError> {
        let g = lock(&self.gate);
        let mut s = self.require(sb, id)?;
        if s.status != StackStatus::UpdateRollbackFailed {
            return Err(busy(&s));
        }
        if let Some(bad) = skip.iter().find(|x| {
            !s.resources
                .get(x.as_str())
                .is_some_and(|r| r.status == "UPDATE_FAILED")
        }) {
            return Err(StackError::new(format!(
                "Resources to skip must have failed to roll back: {bad}"
            )));
        }
        s.principal = principal;
        s.depth = depth;
        s.cancel = false;
        s.revision += 1;
        for (id, r) in &mut s.resources {
            if skip.contains(id) {
                r.action = None;
                r.done = true;
                r.status = "UPDATE_COMPLETE".into();
                r.reason = "Resource update skipped".into();
            } else if !r.done {
                r.pending = None;
                r.issued = false;
            }
        }
        self.status(
            sb,
            &mut s,
            StackStatus::UpdateRollbackInProgress,
            "User Initiated",
        );
        s.seq += 1;
        self.put_new(sb, &s)?;
        drop(g);
        self.spawn(sb, id, s.seq);
        Ok(())
    }

    /// Asks an update under way to stop and roll back.
    pub fn cancel(&self, sb: &SandboxId, id: &str) -> Result<(), StackError> {
        let _g = lock(&self.gate);
        let mut s = self.require(sb, id)?;
        if s.status != StackStatus::UpdateInProgress {
            return Err(StackError::new(format!(
                "CancelUpdateStack cannot be called from current stack status {}",
                s.status.as_str()
            )));
        }
        s.cancel = true;
        self.put_new(sb, &s)
    }

    /// Stops a deployment under way, whether it creates or updates the stack. What it made
    /// stays or goes as `on_failure` says.
    pub fn abort(&self, sb: &SandboxId, id: &str) -> Result<(), StackError> {
        let _g = lock(&self.gate);
        let mut s = self.require(sb, id)?;
        if !matches!(
            s.status,
            StackStatus::CreateInProgress | StackStatus::UpdateInProgress
        ) {
            return Err(StackError::new(format!(
                "nothing is being deployed in status {}",
                s.status.as_str()
            )));
        }
        s.cancel = true;
        self.put_new(sb, &s)
    }

    pub fn save_change_set(&self, sb: &SandboxId, c: &ChangeSet) -> Result<(), StackError> {
        store(&self.host, CHANGE_SETS)
            .put(sb, &self.key(&c.id), c)
            .map_err(|e| StackError::new(e.message))
    }

    pub fn change_sets(&self, sb: &SandboxId, stack_id: &str) -> Vec<ChangeSet> {
        store::<ChangeSet>(&self.host, CHANGE_SETS)
            .list(sb, &self.key(""))
            .into_iter()
            .map(|(_, c)| c)
            .filter(|c| c.stack_id == stack_id)
            .collect()
    }

    pub fn delete_change_set(&self, sb: &SandboxId, id: &str) {
        store::<ChangeSet>(&self.host, CHANGE_SETS).delete(sb, &self.key(id));
    }

    pub fn execute_change_set(
        self: &Arc<Self>,
        sb: &SandboxId,
        set: &ChangeSet,
        principal: Principal,
        depth: u8,
        on_failure: OnFailure,
    ) -> Result<Stack, StackError> {
        let stack = self.require(sb, &set.stack_id)?;
        if stack.revision != set.revision || set.executed {
            return Err(StackError::new(format!(
                "ChangeSet [{}] cannot be executed in its current execution status of [OBSOLETE]",
                set.id
            ))
            .with_code("InvalidChangeSetStatus"));
        }
        let out = self.update(
            sb,
            &set.stack_id,
            Update {
                source: set.source.clone(),
                extra: set.extra.clone(),
                principal,
                depth,
                on_failure,
            },
        )?;
        for mut c in self.change_sets(sb, &set.stack_id) {
            if c.id == set.id {
                c.executed = true;
                self.save_change_set(sb, &c)?;
            } else {
                self.delete_change_set(sb, &c.id);
            }
        }
        Ok(out)
    }

    /// Removes a settled stack's record and history, without touching its resources.
    pub fn forget(&self, sb: &SandboxId, id: &str) {
        let _g = lock(&self.gate);
        store::<Stack>(&self.host, STACKS).delete(sb, &self.key(id));
        let events: Store<StackEvent> = store(&self.host, EVENTS);
        for (k, _) in events.list(sb, &format!("{}\n", self.key(id))) {
            events.delete(sb, &k);
        }
    }

    fn spawn(self: &Arc<Self>, sb: &SandboxId, id: &str, seq: u64) {
        let mut running = lock(&self.running);
        self.spawn_run(&mut running, sb.clone(), id.to_string(), seq);
    }

    /// The lock on `running` keeps the run from removing itself before it is entered.
    fn spawn_run(self: &Arc<Self>, running: &mut Runs, sb: SandboxId, id: String, seq: u64) {
        let run = self.runs.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        let engine = self.clone();
        let key = (sb.clone(), id.clone());
        let task = tokio::spawn(async move {
            engine.drive(&sb, &id, seq).await;
            let mut g = lock(&engine.running);
            let key = (sb, id);
            if g.get(&key).is_some_and(|(r, _)| *r == run) {
                g.remove(&key);
            }
        });
        running.insert(key, (run, task.abort_handle()));
    }

    /// State was replaced: stops every run and continues what the new records have unfinished.
    pub fn restart(self: &Arc<Self>, sandboxes: &[SandboxId]) {
        for (_, (_, run)) in lock(&self.running).drain() {
            run.abort();
        }
        if tokio::runtime::Handle::try_current().is_ok() {
            for sb in sandboxes {
                self.resume_pending(sb);
            }
        }
    }

    /// Continues operations that have no run, as after a state import or a restart.
    pub fn resume_pending(self: &Arc<Self>, sb: &SandboxId) {
        for s in self.list(sb) {
            if !s.status.in_progress() {
                continue;
            }
            let mut running = lock(&self.running);
            if !running.contains_key(&(sb.clone(), s.id.clone())) {
                self.spawn_run(&mut running, sb.clone(), s.id, s.seq);
            }
        }
    }

    /// Waits for the operation under way to settle.
    pub async fn wait(&self, sb: &SandboxId, id: &str) -> Option<Stack> {
        loop {
            let s = self.get(sb, id)?;
            if !s.status.in_progress() {
                return Some(s);
            }
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
    }

    /// Drives the operation whose last write was `seq`. One that began since has a run of its
    /// own, and two would make the same calls.
    async fn drive(self: &Arc<Self>, sb: &SandboxId, id: &str, mut seq: u64) {
        use StackStatus::*;
        loop {
            let Some(mut s) = self.get(sb, id) else {
                return;
            };
            if s.seq != seq || !s.status.in_progress() {
                return;
            }
            let template = match self.template(sb, &s) {
                Ok(t) => t,
                Err(e) => {
                    let failed = match s.status {
                        CreateInProgress | RollbackInProgress => CreateFailed,
                        DeleteInProgress => DeleteFailed,
                        UpdateInProgress | UpdateCompleteCleanupInProgress => UpdateFailed,
                        _ => UpdateRollbackFailed,
                    };
                    self.status(sb, &mut s, failed, e.message);
                    self.save(sb, &mut s);
                    return;
                }
            };
            let went = match s.status {
                CreateInProgress | UpdateInProgress => self.deploy(sb, &mut s, &template).await,
                UpdateRollbackInProgress => self.restore(sb, &mut s, &template).await,
                RollbackInProgress => self.tear_down_all(sb, &mut s, &template, true).await,
                DeleteInProgress => {
                    let rolling_back = s.on_failure == Some(OnFailure::Delete);
                    self.tear_down_all(sb, &mut s, &template, rolling_back)
                        .await
                }
                _ => self.clean_up(sb, &mut s, &template).await,
            };
            if !went {
                return;
            }
            seq = s.seq;
        }
    }

    /// Marks everything a delete or a create rollback has to visit.
    pub(crate) fn enter_teardown(&self, s: &mut Stack) {
        for r in s.resources.values_mut().chain(s.cleanup.iter_mut()) {
            r.reset_call();
        }
    }

    pub(crate) fn slots(s: &Stack) -> Vec<Slot> {
        s.resources
            .keys()
            .cloned()
            .map(Slot::Resource)
            .chain((0..s.cleanup.len()).map(Slot::Cleanup))
            .collect()
    }
}

/// The top-level keys whose values differ between two property sets.
fn changed<'a>(old: &'a Value, new: &'a Value) -> impl Iterator<Item = String> + 'a {
    let keys = |v: &'a Value| v.as_object().into_iter().flat_map(|o| o.keys());
    keys(old)
        .chain(keys(new).filter(move |k| old.get(k.as_str()).is_none()))
        .filter(move |k| old.get(k.as_str()) != new.get(k.as_str()))
        .cloned()
}
