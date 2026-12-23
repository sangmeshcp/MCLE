use mcle_sdk::{Principal, Scope};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// What happens to a resource when its stack stops declaring it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum DeletionPolicy {
    #[default]
    Delete,
    Retain,
    /// Retained, except when the operation that created it is rolled back.
    RetainExceptOnCreate,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ResourceDecl {
    pub logical_id: String,
    pub type_name: String,
    /// May hold unresolved expressions, which only the [`crate::Template`] understands.
    pub properties: Value,
    /// Explicit dependencies and those the template found in references.
    pub depends_on: Vec<String>,
    pub deletion: DeletionPolicy,
    pub update_replace: DeletionPolicy,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Physical {
    pub id: String,
    #[serde(default)]
    pub attributes: Value,
    /// Whatever the provider needs to update or delete the resource later.
    #[serde(default)]
    pub data: Value,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Impact {
    NoChange,
    InPlace,
    Replace,
}

#[derive(Debug)]
pub enum Progress {
    Done(Physical),
    /// Ask again after `after`; `state` is stored and passed to `resume`.
    Wait {
        after: std::time::Duration,
        state: Value,
        /// The resource, if it exists already, so that a rollback deletes it.
        physical: Option<Box<Physical>>,
    },
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct StackError {
    pub code: String,
    pub message: String,
    /// What a failed call left behind, so that rollback deletes it.
    pub physical: Option<Box<Physical>>,
}

impl StackError {
    pub fn new(message: impl Into<String>) -> Self {
        StackError {
            code: "ValidationError".into(),
            message: message.into(),
            physical: None,
        }
    }

    pub fn with_code(mut self, code: impl Into<String>) -> Self {
        self.code = code.into();
        self
    }

    pub fn with_physical(mut self, physical: Physical) -> Self {
        self.physical = Some(Box::new(physical));
        self
    }
}

impl std::fmt::Display for StackError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for StackError {}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum StackStatus {
    #[default]
    ReviewInProgress,
    CreateInProgress,
    CreateFailed,
    CreateComplete,
    RollbackInProgress,
    RollbackFailed,
    RollbackComplete,
    DeleteInProgress,
    DeleteFailed,
    DeleteComplete,
    UpdateInProgress,
    UpdateFailed,
    UpdateCompleteCleanupInProgress,
    UpdateComplete,
    UpdateRollbackInProgress,
    UpdateRollbackFailed,
    UpdateRollbackCompleteCleanupInProgress,
    UpdateRollbackComplete,
}

impl StackStatus {
    pub fn in_progress(self) -> bool {
        use StackStatus::*;
        matches!(
            self,
            CreateInProgress
                | RollbackInProgress
                | DeleteInProgress
                | UpdateInProgress
                | UpdateCompleteCleanupInProgress
                | UpdateRollbackInProgress
                | UpdateRollbackCompleteCleanupInProgress
        )
    }

    pub fn as_str(self) -> String {
        match serde_json::to_value(self) {
            Ok(Value::String(s)) => s,
            _ => String::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum OnFailure {
    /// A failed create is torn down; a failed update is undone.
    Rollback,
    /// A failed create removes the stack.
    Delete,
    /// Stop where the failure happened.
    Keep,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Action {
    Create,
    Update,
    Replace,
    Delete,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ResourceState {
    pub decl: ResourceDecl,
    pub physical: Option<Physical>,
    /// The resolved properties last applied, dynamic references still unexpanded.
    pub applied: Value,
    /// The type that made `physical`, which a new template may change.
    pub built_type: String,
    /// A replacement being made; `physical` stays until it succeeds.
    pub fresh: Option<Physical>,
    /// The deletion policy that applies once the resource is queued for cleanup.
    pub policy: DeletionPolicy,
    pub generation: u32,
    /// `CREATE_COMPLETE`, `UPDATE_FAILED` and so on; empty before anything happened.
    pub status: String,
    pub reason: String,
    /// The call under way, and what it is applying.
    pub action: Option<Action>,
    pub desired: Value,
    pub pending: Option<Value>,
    /// The call has been issued, so a repeat after a restart may find its own work.
    pub issued: bool,
    pub done: bool,
    pub updated: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Output {
    pub key: String,
    pub value: Value,
    pub export: Option<String>,
    pub description: Option<String>,
}

/// The stack as it was before an update, for rollback.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Snapshot {
    pub source: Value,
    pub resources: BTreeMap<String, ResourceState>,
    pub outputs: Vec<Output>,
    pub imports: Vec<String>,
    pub extra: Value,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Stack {
    pub id: String,
    pub name: String,
    pub scope: Option<Scope>,
    pub status: StackStatus,
    pub reason: String,
    /// The template and its arguments, in the dialect's own form.
    pub source: Value,
    pub resources: BTreeMap<String, ResourceState>,
    pub outputs: Vec<Output>,
    pub imports: Vec<String>,
    /// Facade data that belongs to one operation: tags, parameters and the like.
    pub extra: Value,
    /// Facade data that outlives operations, such as termination protection.
    pub settings: Value,
    pub principal: Principal,
    pub depth: u8,
    pub on_failure: Option<OnFailure>,
    pub previous: Option<Snapshot>,
    /// Resources no longer wanted, deleted after the operation settles.
    pub cleanup: Vec<ResourceState>,
    /// Logical ids a delete leaves in place.
    pub retain: Vec<String>,
    pub cancel: bool,
    pub created: String,
    pub updated: Option<String>,
    pub deleted: Option<String>,
    /// Counts operations, so a change set knows the stack moved on.
    pub revision: u64,
    /// Counts writes, so a superseded run stops.
    pub seq: u64,
    pub events: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StackEvent {
    pub id: String,
    pub time: String,
    pub logical_id: String,
    pub physical_id: String,
    pub type_name: String,
    pub status: String,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Change {
    pub action: ChangeAction,
    pub logical_id: String,
    pub physical_id: Option<String>,
    pub type_name: String,
    /// `None` for additions and removals; `Some(None)` when it depends on values that do not
    /// exist yet.
    pub replacement: Option<Option<bool>>,
    /// The top-level properties of a modified resource that change, and whether each one
    /// replaces it (`None` when its new value is not known yet).
    #[serde(default)]
    pub properties: Vec<(String, Option<bool>)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChangeAction {
    Add,
    Modify,
    Remove,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ChangeSet {
    pub id: String,
    pub name: String,
    pub stack_id: String,
    /// The stack's `revision` when the changes were computed.
    pub revision: u64,
    pub source: Value,
    pub extra: Value,
    pub changes: Vec<Change>,
    pub created: String,
    pub executed: bool,
}

/// The deepest a template, or a value built from one, may nest. Stored state wraps values in
/// a few more levels and must stay below the 128 that reading it back accepts.
pub const MAX_VALUE_DEPTH: usize = 64;

/// Whether arrays and objects in `v` nest more than `limit` deep; recursion stops there.
pub fn nests_deeper(v: &Value, limit: usize) -> bool {
    let deeper = |x: &Value| limit == 0 || nests_deeper(x, limit - 1);
    match v {
        Value::Array(a) => a.iter().any(deeper),
        Value::Object(o) => o.values().any(deeper),
        _ => false,
    }
}

/// The bytes `v` takes, roughly.
pub fn weight(v: &Value) -> usize {
    match v {
        Value::String(s) => s.len() + 2,
        Value::Array(a) => a.iter().map(weight).sum::<usize>() + 2,
        Value::Object(o) => o.iter().map(|(k, v)| k.len() + weight(v)).sum::<usize>() + 2,
        _ => 8,
    }
}
