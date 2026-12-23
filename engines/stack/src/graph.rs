//! The phases of an operation, each a walk over resources in dependency order with up to
//! [`PARALLEL`] calls in flight. Every phase can be re-entered from the stored stack.

use crate::engine::StackEngine;
use crate::model::*;
use crate::provider::{ResourceProvider, StackCx, Template};
use mcle_sdk::{SandboxId, Scope};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use tokio::task::JoinSet;

const PARALLEL: usize = 10;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Slot {
    Resource(String),
    Cleanup(usize),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Deploy,
    Restore,
    /// `rolling_back` removes what `RetainExceptOnCreate` would keep.
    Teardown {
        rolling_back: bool,
    },
    /// Removes replaced and undeclared resources; a failure does not fail the operation.
    Cleanup {
        rolled_back: bool,
    },
}

enum Call {
    Create(Value),
    Update(Physical, Value, Value),
    Delete(Physical, Value),
    Resume(Value),
}

impl ResourceState {
    pub(crate) fn reset_call(&mut self) {
        self.action = None;
        self.desired = Value::Null;
        self.pending = None;
        self.issued = false;
        self.done = false;
        self.fresh = None;
    }
}

fn state<'a>(s: &'a mut Stack, slot: &Slot) -> Option<&'a mut ResourceState> {
    match slot {
        Slot::Resource(id) => s.resources.get_mut(id),
        Slot::Cleanup(i) => s.cleanup.get_mut(*i),
    }
}

fn read<'a>(s: &'a Stack, slot: &Slot) -> Option<&'a ResourceState> {
    match slot {
        Slot::Resource(id) => s.resources.get(id),
        Slot::Cleanup(i) => s.cleanup.get(*i),
    }
}

fn physicals(s: &Stack) -> BTreeMap<String, Physical> {
    s.resources
        .iter()
        .filter_map(|(k, r)| Some((k.clone(), r.physical.clone()?)))
        .collect()
}

fn verb(action: Action) -> &'static str {
    match action {
        Action::Create => "CREATE",
        Action::Update | Action::Replace => "UPDATE",
        Action::Delete => "DELETE",
    }
}

async fn perform(
    provider: Arc<dyn ResourceProvider>,
    template: Arc<dyn Template>,
    cx: StackCx,
    call: Call,
    after: Option<std::time::Duration>,
) -> Result<Progress, StackError> {
    if let Some(d) = after {
        tokio::time::sleep(d).await;
    }
    match call {
        Call::Create(props) => {
            let props = template.expand(&cx, props).await?;
            provider.create(&cx, props).await
        }
        Call::Update(current, old, props) => {
            let old = template.expand(&cx, old).await?;
            let props = template.expand(&cx, props).await?;
            provider.update(&cx, &current, old, props).await
        }
        Call::Delete(current, props) => {
            // A value that has since gone must not block the delete.
            let props = template.expand(&cx, props.clone()).await.unwrap_or(props);
            provider.delete(&cx, &current, props).await
        }
        Call::Resume(state) => provider.resume(&cx, state).await,
    }
}

impl StackEngine {
    fn cx(&self, sb: &SandboxId, s: &Stack, r: &ResourceState) -> StackCx {
        StackCx {
            host: self.host.clone(),
            cloud: self.cloud.clone(),
            sandbox: sb.clone(),
            scope: s.scope.clone().unwrap_or(Scope::Ext {
                cloud: self.cloud.clone(),
                parts: vec![],
            }),
            principal: s.principal.clone(),
            stack_id: s.id.clone(),
            stack_name: s.name.clone(),
            logical_id: r.decl.logical_id.clone(),
            type_name: r.decl.type_name.clone(),
            generation: r.generation,
            resumed: r.issued,
            depth: s.depth.saturating_add(1),
            extra: s.extra.clone(),
        }
    }

    fn resource_event(&self, sb: &SandboxId, s: &mut Stack, slot: &Slot, status: &str) {
        let Some(r) = read(s, slot) else { return };
        let (logical, type_name, reason) = (
            r.decl.logical_id.clone(),
            r.decl.type_name.clone(),
            r.reason.clone(),
        );
        let physical = r
            .fresh
            .as_ref()
            .or(r.physical.as_ref())
            .map(|p| p.id.clone())
            .unwrap_or_default();
        let now = self.now();
        if let Some(r) = state(s, slot) {
            r.updated = now;
        }
        self.event(sb, s, (&logical, &type_name, &physical), status, &reason);
    }

    /// Whether everything that must happen before `slot` has happened.
    fn ready(s: &Stack, slot: &Slot, slots: &[Slot], phase: Phase) -> bool {
        let Some(me) = read(s, slot) else {
            return false;
        };
        let undone = |other: &Slot| {
            (other != slot)
                .then(|| read(s, other))
                .flatten()
                .filter(|o| !o.done)
        };
        match phase {
            Phase::Deploy | Phase::Restore => me
                .decl
                .depends_on
                .iter()
                .all(|d| s.resources.get(d).is_none_or(|r| r.done)),
            Phase::Teardown { .. } | Phase::Cleanup { .. } => !slots.iter().any(|other| {
                undone(other).is_some_and(|o| {
                    o.decl.depends_on.contains(&me.decl.logical_id)
                        && !me.decl.depends_on.contains(&o.decl.logical_id)
                })
            }),
        }
    }

    /// Decides what to do for a resource whose turn it is. `None` means nothing needs calling,
    /// and the slot has been settled.
    fn prepare(
        &self,
        sb: &SandboxId,
        s: &mut Stack,
        slot: &Slot,
        template: &Arc<dyn Template>,
        phase: Phase,
    ) -> Option<(Arc<dyn ResourceProvider>, Call)> {
        match phase {
            Phase::Deploy => self.prepare_deploy(sb, s, slot, template),
            Phase::Restore => {
                let r = state(s, slot)?;
                let provider = self.provider(&r.decl.type_name);
                let (Some(provider), Some(current)) = (provider, r.physical.clone()) else {
                    r.done = true;
                    return None;
                };
                if let Some(p) = r.pending.clone() {
                    return Some((provider, Call::Resume(p)));
                }
                let call = Call::Update(current, r.applied.clone(), r.desired.clone());
                let repeat = r.issued;
                r.action = Some(Action::Update);
                r.issued = true;
                r.status = "UPDATE_IN_PROGRESS".into();
                r.reason.clear();
                if !repeat {
                    self.resource_event(sb, s, slot, "UPDATE_IN_PROGRESS");
                }
                Some((provider, call))
            }
            Phase::Teardown { rolling_back } => {
                self.prepare_delete(sb, s, slot, rolling_back, false)
            }
            Phase::Cleanup { rolled_back } => self.prepare_delete(sb, s, slot, rolled_back, true),
        }
    }

    fn fail_slot(&self, sb: &SandboxId, s: &mut Stack, slot: &Slot, action: Action, why: String) {
        let status = format!("{}_FAILED", verb(action));
        if let Some(r) = state(s, slot) {
            r.status = status.clone();
            r.reason = why;
            r.pending = None;
        }
        self.resource_event(sb, s, slot, &status);
        if let Some(r) = state(s, slot) {
            r.action = None;
        }
    }

    fn prepare_deploy(
        &self,
        sb: &SandboxId,
        s: &mut Stack,
        slot: &Slot,
        template: &Arc<dyn Template>,
    ) -> Option<(Arc<dyn ResourceProvider>, Call)> {
        let done = physicals(s);
        let r = state(s, slot)?;
        let type_changed = !r.built_type.is_empty() && r.built_type != r.decl.type_name;
        let provider = self.provider(&r.decl.type_name)?;
        if let Some(action) = r.action {
            if let Some(p) = r.pending.clone() {
                return Some((provider, Call::Resume(p)));
            }
            // Issued before a restart, with the answer lost.
            let call = match (action, r.physical.clone()) {
                (Action::Update, Some(current)) => {
                    Call::Update(current, r.applied.clone(), r.desired.clone())
                }
                _ => Call::Create(r.desired.clone()),
            };
            return Some((provider, call));
        }
        let desired = template
            .resolve(&r.decl.properties, &done)
            .and_then(|v| provider.validate(&v).map(|()| v));
        let existing = r.physical.clone();
        let desired = match desired {
            Ok(v) => v,
            Err(e) => {
                let action = match existing {
                    Some(_) => Action::Update,
                    None => Action::Create,
                };
                self.fail_slot(sb, s, slot, action, e.message);
                return None;
            }
        };
        let action = match &existing {
            None => Action::Create,
            Some(_) if type_changed => Action::Replace,
            Some(_) if desired == r.applied => {
                r.done = true;
                return None;
            }
            Some(_) => match provider.impact(&r.applied, &desired) {
                Impact::NoChange => {
                    r.applied = desired;
                    r.done = true;
                    return None;
                }
                Impact::InPlace => Action::Update,
                Impact::Replace => Action::Replace,
            },
        };
        if action == Action::Replace {
            r.generation += 1;
        }
        r.desired = desired.clone();
        r.action = Some(action);
        r.reason = match action {
            Action::Replace => {
                "Requested update requires the creation of a new physical resource".into()
            }
            _ => String::new(),
        };
        r.status = format!("{}_IN_PROGRESS", verb(action));
        let call = match (action, existing) {
            (Action::Update, Some(current)) => Call::Update(current, r.applied.clone(), desired),
            _ => Call::Create(desired),
        };
        let status = r.status.clone();
        self.resource_event(sb, s, slot, &status);
        Some((provider, call))
    }

    fn prepare_delete(
        &self,
        sb: &SandboxId,
        s: &mut Stack,
        slot: &Slot,
        rolling_back: bool,
        replaced: bool,
    ) -> Option<(Arc<dyn ResourceProvider>, Call)> {
        let kept_by_request = matches!(slot, Slot::Resource(id) if s.retain.contains(id));
        let r = state(s, slot)?;
        let type_name = if r.built_type.is_empty() {
            r.decl.type_name.clone()
        } else {
            r.built_type.clone()
        };
        let Some(current) = r.physical.clone() else {
            r.done = true;
            if !r.status.is_empty() && r.status != "DELETE_COMPLETE" {
                r.status = "DELETE_COMPLETE".into();
                r.reason.clear();
                self.resource_event(sb, s, slot, "DELETE_COMPLETE");
            }
            return None;
        };
        if let Some(p) = r.pending.clone() {
            let provider = self.provider(&type_name)?;
            return Some((provider, Call::Resume(p)));
        }
        let policy = if replaced { r.policy } else { r.decl.deletion };
        let keep = kept_by_request
            || match policy {
                DeletionPolicy::Delete => false,
                DeletionPolicy::Retain => true,
                DeletionPolicy::RetainExceptOnCreate => !rolling_back,
            };
        if keep {
            r.done = true;
            r.status = "DELETE_SKIPPED".into();
            r.reason.clear();
            self.resource_event(sb, s, slot, "DELETE_SKIPPED");
            return None;
        }
        let Some(provider) = self.provider(&type_name) else {
            self.fail_slot(
                sb,
                s,
                slot,
                Action::Delete,
                format!("no provider for {type_name}"),
            );
            return None;
        };
        let applied = r.applied.clone();
        let repeat = r.issued;
        r.action = Some(Action::Delete);
        r.issued = true;
        r.status = "DELETE_IN_PROGRESS".into();
        r.reason.clear();
        if !repeat {
            self.resource_event(sb, s, slot, "DELETE_IN_PROGRESS");
        }
        Some((provider, Call::Delete(current, applied)))
    }

    /// Records the outcome of a call that finished; `false` if it failed.
    fn settle(
        &self,
        sb: &SandboxId,
        s: &mut Stack,
        slot: &Slot,
        result: Result<Physical, StackError>,
    ) -> bool {
        let Some(r) = state(s, slot) else {
            return true;
        };
        let Some(action) = r.action else { return true };
        match result {
            Ok(new) => {
                let status = format!("{}_COMPLETE", verb(action));
                let mut replaced = None;
                if action == Action::Delete {
                    r.status = status.clone();
                    r.pending = None;
                    self.resource_event(sb, s, slot, &status);
                    if let Some(r) = state(s, slot) {
                        r.physical = None;
                        r.action = None;
                        r.done = true;
                    }
                    return true;
                }
                if let Some(old) = r.physical.take() {
                    // A provider may answer an update with a new resource, which replaces the
                    // old one. A create holds its own resource from the first answer on.
                    if action != Action::Create && (action == Action::Replace || old.id != new.id) {
                        replaced = Some(ResourceState {
                            decl: r.decl.clone(),
                            physical: Some(old),
                            applied: r.applied.clone(),
                            built_type: r.built_type.clone(),
                            policy: r.decl.update_replace,
                            generation: r.generation.saturating_sub(1),
                            ..Default::default()
                        });
                    }
                }
                r.physical = Some(new);
                r.fresh = None;
                r.applied = std::mem::take(&mut r.desired);
                r.built_type = r.decl.type_name.clone();
                r.status = status.clone();
                r.reason.clear();
                r.pending = None;
                r.done = true;
                self.resource_event(sb, s, slot, &status);
                if let Some(r) = state(s, slot) {
                    r.action = None;
                }
                if let Some(old) = replaced {
                    s.cleanup.push(old);
                }
                true
            }
            Err(e) => {
                if let Some(partial) = e.physical {
                    match action {
                        Action::Create => {
                            r.physical = Some(*partial);
                            r.applied = r.desired.clone();
                            r.built_type = r.decl.type_name.clone();
                        }
                        Action::Replace => r.fresh = Some(*partial),
                        Action::Update | Action::Delete => {}
                    }
                }
                self.fail_slot(sb, s, slot, action, e.message);
                false
            }
        }
    }

    /// Runs one phase. Returns the failed slots, or `None` if another run took over.
    async fn walk(
        &self,
        sb: &SandboxId,
        s: &mut Stack,
        slots: Vec<Slot>,
        template: &Arc<dyn Template>,
        phase: Phase,
    ) -> Option<Vec<Slot>> {
        let stop_on_failure = matches!(phase, Phase::Deploy | Phase::Restore);
        let mut calls: JoinSet<(Slot, Result<Progress, StackError>)> = JoinSet::new();
        let mut started: BTreeSet<Slot> = BTreeSet::new();
        let mut waiting: BTreeMap<Slot, tokio::task::AbortHandle> = BTreeMap::new();
        let mut failed: Vec<Slot> = Vec::new();
        loop {
            // A cancel arrives beside the run's own writes.
            if phase == Phase::Deploy {
                s.cancel |= self.get(sb, &s.id).is_some_and(|x| x.cancel);
            }
            let stopping =
                stop_on_failure && (!failed.is_empty() || s.cancel && phase == Phase::Deploy);
            let mut settled = true;
            let mut due = Vec::new();
            while settled && !stopping && calls.len() + due.len() < PARALLEL {
                settled = false;
                for slot in &slots {
                    if calls.len() + due.len() >= PARALLEL {
                        break;
                    }
                    if started.contains(slot)
                        || read(s, slot).is_none_or(|r| r.done)
                        || !Self::ready(s, slot, &slots, phase)
                    {
                        continue;
                    }
                    started.insert(slot.clone());
                    match self.prepare(sb, s, slot, template, phase) {
                        Some((provider, call)) => {
                            let Some(r) = read(s, slot) else { continue };
                            due.push((slot.clone(), provider, self.cx(sb, s, r), call));
                        }
                        None => {
                            settled = true;
                            if read(s, slot).is_some_and(|r| !r.done) {
                                failed.push(slot.clone());
                                if stop_on_failure {
                                    break;
                                }
                            }
                        }
                    }
                }
                if stop_on_failure && !failed.is_empty() {
                    break;
                }
            }
            // Recorded as issued before the call is made: state exported or restarted in between
            // must not take what the call made for someone else's.
            for slot in &started {
                if let Some(r) = state(s, slot) {
                    if r.action.is_some() {
                        r.issued = true;
                    }
                }
            }
            if !self.save(sb, s) {
                return None;
            }
            for (slot, provider, cx, call) in due {
                let (t, key) = (template.clone(), slot.clone());
                let resume = matches!(call, Call::Resume(_));
                let after = resume.then_some(std::time::Duration::ZERO);
                let handle =
                    calls.spawn(async move { (key, perform(provider, t, cx, call, after).await) });
                if resume {
                    waiting.insert(slot, handle);
                }
            }
            if stop_on_failure && (!failed.is_empty() || s.cancel && phase == Phase::Deploy) {
                // Waits could outlast the operation; calls in flight are let finish.
                for (slot, handle) in std::mem::take(&mut waiting) {
                    handle.abort();
                    let action = read(s, &slot).and_then(|r| r.action);
                    if let Some(a) = action {
                        self.fail_slot(sb, s, &slot, a, "Resource operation cancelled".into());
                    }
                }
            }
            let Some(joined) = calls.join_next().await else {
                break;
            };
            let (slot, result) = match joined {
                Ok(x) => x,
                Err(e) if e.is_cancelled() => continue,
                Err(e) => {
                    let lost: Vec<Slot> = started
                        .iter()
                        .filter(|x| read(s, x).is_some_and(|r| r.action.is_some()))
                        .cloned()
                        .collect();
                    for slot in lost {
                        let action = read(s, &slot).and_then(|r| r.action);
                        if let Some(a) = action {
                            self.fail_slot(sb, s, &slot, a, format!("Internal failure: {e}"));
                            failed.push(slot);
                        }
                    }
                    calls.abort_all();
                    continue;
                }
            };
            waiting.remove(&slot);
            // A superseded run must not record what its calls did.
            if self.get(sb, &s.id).is_none_or(|x| x.seq != s.seq) {
                return None;
            }
            match result {
                Ok(Progress::Done(physical)) => {
                    self.settle(sb, s, &slot, Ok(physical));
                }
                Ok(Progress::Wait {
                    after,
                    state: pending,
                    physical,
                }) => {
                    let Some(r) = state(s, &slot) else { continue };
                    r.pending = Some(pending.clone());
                    if let Some(p) = physical {
                        match r.action {
                            Some(Action::Create) => {
                                r.physical = Some(*p);
                                r.applied = r.desired.clone();
                                r.built_type = r.decl.type_name.clone();
                            }
                            Some(Action::Replace) => r.fresh = Some(*p),
                            _ => {}
                        }
                    }
                    let provider = self.provider(&r.decl.type_name);
                    if let (Some(provider), Some(r)) = (provider, read(s, &slot)) {
                        let cx = self.cx(sb, s, r);
                        let (t, key) = (template.clone(), slot.clone());
                        let handle = calls.spawn(async move {
                            let call = Call::Resume(pending);
                            (key, perform(provider, t, cx, call, Some(after)).await)
                        });
                        waiting.insert(slot.clone(), handle);
                    }
                }
                Err(e) => {
                    if !self.settle(sb, s, &slot, Err(e)) {
                        failed.push(slot);
                    }
                }
            }
        }
        Some(failed)
    }

    pub(crate) async fn deploy(
        &self,
        sb: &SandboxId,
        s: &mut Stack,
        template: &Arc<dyn Template>,
    ) -> bool {
        let creating = s.status == StackStatus::CreateInProgress;
        let decls = template.resources();
        let slots = decls
            .iter()
            .map(|d| Slot::Resource(d.logical_id.clone()))
            .collect();
        let Some(failed) = self.walk(sb, s, slots, template, Phase::Deploy).await else {
            return false;
        };
        self.conclude(sb, s, |s| {
            let mut failure = (!failed.is_empty()).then(|| {
                let names: Vec<&str> = failed
                    .iter()
                    .filter_map(|x| read(s, x).map(|r| r.decl.logical_id.as_str()))
                    .collect();
                format!(
                    "The following resource(s) failed to {}: [{}]. ",
                    if creating { "create" } else { "update" },
                    names.join(", ")
                )
            });
            if failure.is_none() && s.cancel {
                failure = Some("User Initiated".into());
            }
            if failure.is_none() {
                match template
                    .outputs(&physicals(s))
                    .and_then(|o| self.exportable(sb, s, o))
                {
                    Ok(outputs) => s.outputs = outputs,
                    Err(e) => failure = Some(e.message),
                }
            }
            match failure {
                None if creating => {
                    self.status(sb, s, StackStatus::CreateComplete, "");
                    s.on_failure = None;
                }
                None => {
                    let declared: BTreeSet<String> =
                        decls.iter().map(|d| d.logical_id.clone()).collect();
                    let gone: Vec<String> = s
                        .resources
                        .keys()
                        .filter(|k| !declared.contains(*k))
                        .cloned()
                        .collect();
                    for id in gone {
                        if let Some(mut r) = s.resources.remove(&id) {
                            r.policy = r.decl.deletion;
                            s.cleanup.push(r);
                        }
                    }
                    for r in &mut s.cleanup {
                        r.reset_call();
                    }
                    self.status(sb, s, StackStatus::UpdateCompleteCleanupInProgress, "");
                }
                Some(reason) => self.give_up(sb, s, creating, reason),
            }
        })
    }

    /// Checks the export names of new outputs against other stacks and their importers.
    fn exportable(
        &self,
        sb: &SandboxId,
        s: &Stack,
        outputs: Vec<Output>,
    ) -> Result<Vec<Output>, StackError> {
        let Some(scope) = &s.scope else {
            return Ok(outputs);
        };
        let exports = self.exports(sb, scope);
        let mut names = BTreeSet::new();
        for o in &outputs {
            let Some(name) = &o.export else { continue };
            let taken = exports.get(name).filter(|(_, by)| by != &s.id);
            if !names.insert(name) || taken.is_some() {
                return Err(StackError::new(format!(
                    "Export with name {name} is already exported by stack {}",
                    taken.map_or(s.name.as_str(), |(_, by)| by)
                )));
            }
        }
        for old in &s.outputs {
            let Some(name) = &old.export else { continue };
            let kept = outputs
                .iter()
                .any(|o| o.export.as_ref() == Some(name) && o.value == old.value);
            let users = self.importers(sb, scope, name);
            if !kept && !users.is_empty() {
                return Err(StackError::new(format!(
                    "Cannot update export {name} as it is in use by {}",
                    users.join(", ")
                )));
            }
        }
        Ok(outputs)
    }

    fn give_up(&self, sb: &SandboxId, s: &mut Stack, creating: bool, reason: String) {
        // Half-made replacements are nobody's resource from here on.
        let half: Vec<ResourceState> = s
            .resources
            .values_mut()
            .filter_map(|r| {
                let fresh = r.fresh.take()?;
                Some(ResourceState {
                    decl: r.decl.clone(),
                    physical: Some(fresh),
                    applied: r.desired.clone(),
                    built_type: r.decl.type_name.clone(),
                    generation: r.generation,
                    ..Default::default()
                })
            })
            .collect();
        s.cleanup.extend(half);
        match (s.on_failure.unwrap_or(OnFailure::Rollback), creating) {
            (OnFailure::Keep, true) => self.status(sb, s, StackStatus::CreateFailed, reason),
            (OnFailure::Keep, false) => self.status(sb, s, StackStatus::UpdateFailed, reason),
            (OnFailure::Delete, true) => {
                self.enter_teardown(s);
                self.status(sb, s, StackStatus::DeleteInProgress, reason);
            }
            (_, true) => {
                self.enter_teardown(s);
                let reason = format!("{reason}Rollback requested by user.");
                self.status(sb, s, StackStatus::RollbackInProgress, reason);
            }
            (_, false) => {
                self.enter_restore(s);
                self.status(sb, s, StackStatus::UpdateRollbackInProgress, reason);
            }
        }
    }

    /// Lays the stack out as it was, leaving to be done what has to be called to get there.
    fn enter_restore(&self, s: &mut Stack) {
        let previous = s.previous.clone().unwrap_or_default();
        let mut current = std::mem::take(&mut s.resources);
        let mut kept: BTreeSet<(String, String)> = BTreeSet::new();
        for (id, old) in &previous.resources {
            let mut r = old.clone();
            r.reset_call();
            r.done = true;
            r.status = old.status.clone();
            if let Some(physical) = &old.physical {
                kept.insert((old.built_type.clone(), physical.id.clone()));
            }
            if let Some(cur) = current.remove(id) {
                let id_of = |p: &Option<Physical>| p.as_ref().map(|p| p.id.clone());
                if id_of(&cur.physical) != id_of(&old.physical) {
                    if cur.physical.is_some() {
                        s.cleanup.push(ResourceState {
                            policy: DeletionPolicy::Delete,
                            ..cur
                        });
                    }
                } else if cur.applied != old.applied || cur.status == "UPDATE_FAILED" {
                    let from = match cur.status.as_str() {
                        "UPDATE_FAILED" if !cur.desired.is_null() => cur.desired.clone(),
                        _ => cur.applied.clone(),
                    };
                    r.physical = cur.physical;
                    r.generation = cur.generation;
                    r.applied = from;
                    r.desired = old.applied.clone();
                    r.done = false;
                }
            }
            s.resources.insert(id.clone(), r);
        }
        for (_, mut r) in current {
            if r.physical.is_some() {
                r.policy = DeletionPolicy::Delete;
                s.cleanup.push(r);
            }
        }
        s.cleanup.retain(|r| {
            r.physical
                .as_ref()
                .is_some_and(|p| !kept.contains(&(r.built_type.clone(), p.id.clone())))
        });
        s.cancel = false;
    }

    pub(crate) async fn restore(
        &self,
        sb: &SandboxId,
        s: &mut Stack,
        template: &Arc<dyn Template>,
    ) -> bool {
        let slots = s.resources.keys().cloned().map(Slot::Resource).collect();
        // The stored template is the new one; dynamic references expand the same either way.
        let Some(failed) = self.walk(sb, s, slots, template, Phase::Restore).await else {
            return false;
        };
        if failed.is_empty() {
            if let Some(p) = s.previous.clone() {
                s.source = p.source;
                s.outputs = p.outputs;
                s.imports = p.imports;
                s.extra = p.extra;
            }
            for r in &mut s.cleanup {
                r.reset_call();
            }
            self.status(
                sb,
                s,
                StackStatus::UpdateRollbackCompleteCleanupInProgress,
                "",
            );
        } else {
            let reason = format!(
                "The following resource(s) failed to update: [{}]. ",
                failed
                    .iter()
                    .filter_map(|x| read(s, x).map(|r| r.decl.logical_id.clone()))
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            self.status(sb, s, StackStatus::UpdateRollbackFailed, reason);
        }
        self.save(sb, s)
    }

    pub(crate) async fn tear_down_all(
        &self,
        sb: &SandboxId,
        s: &mut Stack,
        template: &Arc<dyn Template>,
        rolling_back: bool,
    ) -> bool {
        let deleting = s.status == StackStatus::DeleteInProgress;
        let slots = Self::slots(s);
        let phase = Phase::Teardown { rolling_back };
        let Some(mut failed) = self.walk(sb, s, slots, template, phase).await else {
            return false;
        };
        // What a failed resource depends on was never tried.
        let untried: Vec<Slot> = Self::slots(s)
            .into_iter()
            .filter(|x| {
                !failed.contains(x) && read(s, x).is_some_and(|r| !r.done && r.physical.is_some())
            })
            .collect();
        failed.extend(untried);
        if failed.is_empty() {
            if deleting {
                s.outputs.clear();
                s.imports.clear();
                s.deleted = Some(self.now());
                self.status(sb, s, StackStatus::DeleteComplete, "");
            } else {
                self.status(sb, s, StackStatus::RollbackComplete, "");
            }
            s.cleanup.clear();
        } else {
            let names: Vec<String> = failed
                .iter()
                .filter_map(|x| read(s, x).filter(|r| r.status == "DELETE_FAILED"))
                .map(|r| r.decl.logical_id.clone())
                .collect();
            let status = if deleting {
                StackStatus::DeleteFailed
            } else {
                StackStatus::RollbackFailed
            };
            let reason = format!(
                "The following resource(s) failed to delete: [{}]. ",
                names.join(", ")
            );
            self.status(sb, s, status, reason);
        }
        self.save(sb, s)
    }

    pub(crate) async fn clean_up(
        &self,
        sb: &SandboxId,
        s: &mut Stack,
        template: &Arc<dyn Template>,
    ) -> bool {
        let rolled_back = s.status == StackStatus::UpdateRollbackCompleteCleanupInProgress;
        let slots = (0..s.cleanup.len()).map(Slot::Cleanup).collect();
        let phase = Phase::Cleanup { rolled_back };
        if self.walk(sb, s, slots, template, phase).await.is_none() {
            return false;
        }
        // AWS leaves a resource it could not clean up behind, with its event.
        s.cleanup.clear();
        s.previous = None;
        s.on_failure = None;
        let done = if rolled_back {
            StackStatus::UpdateRollbackComplete
        } else {
            StackStatus::UpdateComplete
        };
        self.status(sb, s, done, "");
        self.save(sb, s)
    }
}
