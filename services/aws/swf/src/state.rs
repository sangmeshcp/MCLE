use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Clone, Serialize, Deserialize)]
pub struct Domain {
    pub name: String,
    pub arn: String,
    pub description: Option<String>,
    pub deprecated: bool,
    /// Days, or `NONE`.
    pub retention: String,
    pub tags: BTreeMap<String, String>,
}

/// A workflow or activity type.
#[derive(Clone, Serialize, Deserialize)]
pub struct Type {
    pub name: String,
    pub version: String,
    pub description: Option<String>,
    pub deprecated: bool,
    pub created_ms: i64,
    pub deprecated_ms: Option<i64>,
    /// The `default…` members of the registration, without the prefix.
    pub defaults: BTreeMap<String, Value>,
}

impl Type {
    pub fn default_str(&self, key: &str) -> Option<String> {
        self.defaults
            .get(key)
            .and_then(Value::as_str)
            .map(str::to_string)
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Config {
    pub task_list: String,
    pub task_priority: Option<String>,
    pub execution_timeout: String,
    pub task_timeout: String,
    pub child_policy: String,
    pub lambda_role: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Decision {
    pub scheduled_id: i64,
    pub scheduled_ms: i64,
    pub task_list: String,
    /// Set when the task is scheduled on the sticky list.
    pub schedule_deadline: Option<i64>,
    pub started: Option<StartedDecision>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct StartedDecision {
    pub event_id: i64,
    pub deadline: Option<i64>,
    pub token: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Activity {
    pub scheduled_id: i64,
    pub scheduled_ms: i64,
    pub type_name: String,
    pub type_version: String,
    pub task_list: String,
    pub priority: Option<String>,
    pub input: Option<String>,
    pub schedule_to_start_deadline: Option<i64>,
    pub schedule_to_close_deadline: Option<i64>,
    pub start_to_close: Option<String>,
    pub heartbeat: Option<String>,
    pub started: Option<StartedActivity>,
    pub cancel_requested_id: Option<i64>,
    pub details: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct StartedActivity {
    pub event_id: i64,
    pub token: String,
    pub close_deadline: Option<i64>,
    pub heartbeat_deadline: Option<i64>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Timer {
    pub started_id: i64,
    pub fire_ms: i64,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Child {
    pub workflow_id: String,
    pub run_id: String,
    pub started_id: i64,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Parent {
    pub workflow_id: String,
    pub run_id: String,
    pub initiated_id: i64,
    pub started_id: i64,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Execution {
    pub workflow_id: String,
    pub run_id: String,
    pub type_name: String,
    pub type_version: String,
    pub config: Config,
    pub input: Option<String>,
    pub tags: Vec<String>,
    pub parent: Option<Parent>,
    pub start_ms: i64,
    pub close_ms: Option<i64>,
    pub close_status: Option<String>,
    pub deadline: Option<i64>,
    pub cancel_requested: bool,
    pub events: Vec<Value>,
    pub decision: Option<Decision>,
    /// Events that need a decision arrived while one was running.
    pub need_decision: bool,
    pub previous_started: i64,
    /// The sticky task list named by the last decision, and its schedule-to-start timeout.
    pub sticky: Option<(String, Option<String>)>,
    pub context: Option<String>,
    pub latest_activity_ms: Option<i64>,
    pub activities: BTreeMap<String, Activity>,
    pub timers: BTreeMap<String, Timer>,
    /// Open child executions by the id of the event that initiated them.
    pub children: BTreeMap<i64, Child>,
}

impl Execution {
    pub fn open(&self) -> bool {
        self.close_status.is_none()
    }
}
