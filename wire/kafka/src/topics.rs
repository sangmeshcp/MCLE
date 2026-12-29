//! Topic administration for control planes that manage this server's topics over another
//! protocol, so that both see one topic with one configuration.

use crate::admin;
use mcle_engine_log::LogEngine;
use mcle_sdk::SandboxId;
use serde_json::{json, Map, Value};

pub const MAX_PARTITIONS: usize = 10_000;

#[derive(Debug, PartialEq, Eq)]
pub enum TopicError {
    InvalidName,
    Exists,
    NotFound,
    Partitions,
    /// An unknown setting, or a value the setting does not take.
    Config(String),
}

pub struct Topic {
    pub name: String,
    pub partitions: usize,
    /// Every setting MCLE keeps, with the topic's own values over the defaults.
    pub configs: Vec<(&'static str, String)>,
}

/// The log that holds `topic`'s records.
pub fn log_key(topic: &str) -> String {
    crate::key(topic)
}

/// Applies `changes` to a topic's own settings; `None` puts a setting back to its default.
fn set(
    settings: &mut Map<String, Value>,
    changes: &[(String, Option<String>)],
) -> Result<(), TopicError> {
    for (name, value) in changes {
        let operation = if value.is_some() {
            admin::SET
        } else {
            admin::DELETE
        };
        admin::apply(settings, name, operation, value.as_deref())
            .map_err(|(_, why)| TopicError::Config(why))?;
    }
    Ok(())
}

pub fn get(logs: &LogEngine, sb: &SandboxId, name: &str) -> Result<Topic, TopicError> {
    let key = crate::key(name);
    let config = logs.config(sb, &key).ok_or(TopicError::NotFound)?;
    let partitions = logs
        .partitions(sb, &key)
        .map_err(|_| TopicError::NotFound)?
        .len();
    let own = admin::overrides(&config);
    let configs = admin::DEFAULTS
        .iter()
        .map(|(n, d)| {
            let value = own.get(*n).and_then(Value::as_str).unwrap_or(d);
            (*n, value.to_string())
        })
        .collect();
    Ok(Topic {
        name: name.to_string(),
        partitions,
        configs,
    })
}

/// Every topic of the sandbox, by name.
pub fn list(logs: &LogEngine, sb: &SandboxId) -> Vec<Topic> {
    logs.list(sb, crate::PREFIX)
        .into_iter()
        .filter_map(|(key, _)| get(logs, sb, key.strip_prefix(crate::PREFIX)?).ok())
        .collect()
}

pub fn create(
    logs: &LogEngine,
    sb: &SandboxId,
    name: &str,
    partitions: usize,
    settings: &[(String, Option<String>)],
) -> Result<(), TopicError> {
    if !crate::valid_topic(name) {
        return Err(TopicError::InvalidName);
    }
    if !(1..=MAX_PARTITIONS).contains(&partitions) {
        return Err(TopicError::Partitions);
    }
    let mut own = Map::new();
    set(&mut own, settings)?;
    let created = logs
        .create(
            sb,
            &crate::key(name),
            vec![json!(null); partitions],
            admin::config(own),
        )
        .map_err(|_| TopicError::InvalidName)?;
    created.then_some(()).ok_or(TopicError::Exists)
}

/// Adds partitions up to `partitions` and changes settings. Nothing changes if either is refused.
pub fn update(
    logs: &LogEngine,
    sb: &SandboxId,
    name: &str,
    partitions: Option<usize>,
    settings: &[(String, Option<String>)],
) -> Result<(), TopicError> {
    // Two increases at once must not both be added to the same count.
    static CHANGES: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _changes = CHANGES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let current = get(logs, sb, name)?;
    let more = match partitions {
        Some(n) if n > MAX_PARTITIONS || n <= current.partitions => {
            return Err(TopicError::Partitions)
        }
        Some(n) => n - current.partitions,
        None => 0,
    };
    // Checked on a copy first, so that a refused setting leaves the partitions alone.
    set(&mut Map::new(), settings)?;
    let key = crate::key(name);
    if more > 0 {
        logs.add_partitions(sb, &key, vec![Value::Null; more])
            .map_err(|_| TopicError::NotFound)?;
    }
    if !settings.is_empty() {
        let mut refused = None;
        logs.configure(sb, &key, |c| {
            let mut own = admin::overrides(c);
            match set(&mut own, settings) {
                Ok(()) => *c = admin::config(own),
                Err(e) => refused = Some(e),
            }
        })
        .map_err(|_| TopicError::NotFound)?;
        if let Some(e) = refused {
            return Err(e);
        }
    }
    Ok(())
}

pub fn delete(logs: &LogEngine, sb: &SandboxId, name: &str) -> Result<(), TopicError> {
    logs.remove(sb, &crate::key(name))
        .then_some(())
        .ok_or(TopicError::NotFound)
}
