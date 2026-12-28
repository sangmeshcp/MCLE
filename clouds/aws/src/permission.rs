//! The statements `AddPermission` and `RemovePermission` keep in a resource policy, as SQS and
//! SNS write them.

use serde_json::{json, Value};

fn parse(policy: Option<&str>, resource: &str, default_id: &str) -> Value {
    policy
        .and_then(|p| serde_json::from_str::<Value>(p).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| {
            json!({"Version": "2008-10-17", "Id": format!("{resource}/{default_id}"), "Statement": []})
        })
}

fn statements(doc: &Value) -> Vec<Value> {
    doc["Statement"].as_array().cloned().unwrap_or_default()
}

/// The policy with a statement allowing `accounts` the `actions` of `service` on `resource`.
/// `None` when the label is taken.
pub fn add(
    policy: Option<&str>,
    service: &str,
    resource: &str,
    label: &str,
    accounts: &[&str],
    actions: &[&str],
) -> Option<String> {
    let mut doc = parse(
        policy,
        resource,
        &format!("{}DefaultPolicy", service.to_ascii_uppercase()),
    );
    let mut all = statements(&doc);
    if all.iter().any(|s| s["Sid"] == label) {
        return None;
    }
    let principals: Vec<String> = accounts
        .iter()
        .map(|a| format!("arn:aws:iam::{a}:root"))
        .collect();
    let actions: Vec<String> = actions.iter().map(|a| format!("{service}:{a}")).collect();
    all.push(json!({
        "Sid": label, "Effect": "Allow", "Principal": {"AWS": principals},
        "Action": actions, "Resource": resource,
    }));
    doc["Statement"] = Value::Array(all);
    Some(doc.to_string())
}

/// The policy without the statement of `label`; `None` when there is no such statement.
pub fn remove(policy: Option<&str>, label: &str) -> Option<String> {
    let mut doc = parse(policy, "", "");
    let mut all = statements(&doc);
    let before = all.len();
    all.retain(|s| s["Sid"] != label);
    if all.len() == before {
        return None;
    }
    doc["Statement"] = Value::Array(all);
    Some(doc.to_string())
}
