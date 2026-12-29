//! Topic administration: configurations and partition counts.
//!
//! A topic's settings are stored with its log. Only `retention.ms` changes what the log does.

use crate::{
    key, s, valid_topic, Broker, DEFAULT_RETENTION_SECS, INVALID_CONFIG, INVALID_PARTITIONS,
    INVALID_REQUEST, NONE, UNKNOWN_TOPIC_OR_PARTITION,
};
use kafka_protocol::messages::alter_configs_response::AlterConfigsResourceResponse;
use kafka_protocol::messages::create_partitions_response::CreatePartitionsTopicResult;
use kafka_protocol::messages::describe_configs_response::{
    DescribeConfigsResourceResult, DescribeConfigsResult,
};
use kafka_protocol::messages::incremental_alter_configs_response::AlterConfigsResourceResponse as IncrementalResponse;
use kafka_protocol::messages::*;
use mcle_engine_log::Config;
use mcle_sdk::SandboxId;
use serde_json::{json, Map, Value};

/// Kafka's resource type of a topic.
const TOPIC: i8 = 2;
const BROKER: i8 = 4;
const DYNAMIC_TOPIC_CONFIG: i8 = 1;
const DEFAULT_CONFIG: i8 = 5;
pub(crate) const SET: i8 = 0;
pub(crate) const DELETE: i8 = 1;
const MAX_PARTITIONS: i32 = 10_000;
const MAX_VALUE: usize = 1024;

/// The topic settings MCLE keeps, with Kafka's defaults.
pub(crate) const DEFAULTS: [(&str, &str); 11] = [
    ("cleanup.policy", "delete"),
    ("compression.type", "producer"),
    ("max.message.bytes", "1048588"),
    ("message.timestamp.type", "CreateTime"),
    ("message.audit.enable", "false"),
    ("min.insync.replicas", "1"),
    ("retention.bytes", "-1"),
    ("retention.ms", "604800000"),
    ("segment.bytes", "1073741824"),
    ("segment.index.bytes", "10485760"),
    ("segment.ms", "604800000"),
];

pub(crate) fn known(name: &str) -> bool {
    DEFAULTS.iter().any(|(n, _)| *n == name)
}

/// What `retention.ms` asks of the log: a number of seconds, or forever for a negative value.
pub(crate) fn retention(ms: Option<&str>) -> Option<u64> {
    ms.and_then(|v| v.parse::<i64>().ok())
        .map_or(Some(DEFAULT_RETENTION_SECS), |ms| {
            (ms >= 0).then(|| (ms as u64).div_ceil(1000))
        })
}

/// A topic's configuration as stored: the settings that were given to it.
pub(crate) fn config(set: Map<String, Value>) -> Config {
    Config {
        retention: retention(set.get("retention.ms").and_then(Value::as_str)),
        meta: json!({ "configs": set }),
    }
}

/// [`config`], refusing what `AlterConfigs` would refuse.
pub(crate) fn checked(configs: &Map<String, Value>) -> Result<Config, String> {
    let mut set = Map::new();
    for (name, value) in configs {
        apply(&mut set, name, SET, value.as_str()).map_err(|(_, why)| why)?;
    }
    Ok(config(set))
}

pub(crate) fn overrides(c: &Config) -> Map<String, Value> {
    c.meta["configs"].as_object().cloned().unwrap_or_default()
}

/// Applies one change to the stored settings; `Err` names what was wrong.
pub(crate) fn apply(
    set: &mut Map<String, Value>,
    name: &str,
    operation: i8,
    value: Option<&str>,
) -> Result<(), (i16, String)> {
    if !known(name) {
        return Err((INVALID_CONFIG, format!("Unknown topic config name: {name}")));
    }
    match (operation, value) {
        (SET, Some(v)) if v.len() <= MAX_VALUE => {
            let number = DEFAULTS
                .iter()
                .any(|(n, d)| *n == name && d.parse::<i64>().is_ok());
            if number && v.parse::<i64>().is_err() {
                return Err((INVALID_CONFIG, format!("{name} must be a number")));
            }
            set.insert(name.to_string(), json!(v));
        }
        (DELETE, _) => {
            set.remove(name);
        }
        _ => {
            return Err((
                INVALID_REQUEST,
                format!("Unsupported change to the config {name}"),
            ))
        }
    }
    Ok(())
}

impl Broker {
    pub(crate) fn describe_configs(
        &self,
        sb: &SandboxId,
        r: DescribeConfigsRequest,
    ) -> DescribeConfigsResponse {
        let mut out = DescribeConfigsResponse::default();
        out.results = r
            .resources
            .into_iter()
            .map(|res| {
                let mut d = DescribeConfigsResult::default();
                d.resource_type = res.resource_type;
                d.resource_name = res.resource_name.clone();
                if res.resource_type == BROKER {
                    return d;
                }
                if res.resource_type != TOPIC {
                    d.error_code = INVALID_REQUEST;
                    return d;
                }
                let Some(c) = self.logs.config(sb, &key(&res.resource_name)) else {
                    d.error_code = UNKNOWN_TOPIC_OR_PARTITION;
                    return d;
                };
                let set = overrides(&c);
                let wanted = res.configuration_keys;
                d.configs = DEFAULTS
                    .iter()
                    .filter(|(n, _)| {
                        // A broker takes an empty list, like none, to ask for every setting.
                        wanted
                            .as_ref()
                            .is_none_or(|w| w.is_empty() || w.iter().any(|k| k.as_str() == *n))
                    })
                    .map(|(name, default)| {
                        let own = set.get(*name).and_then(Value::as_str);
                        let mut e = DescribeConfigsResourceResult::default();
                        e.name = s(name);
                        e.value = Some(s(own.unwrap_or(default)));
                        e.config_source = if own.is_some() {
                            DYNAMIC_TOPIC_CONFIG
                        } else {
                            DEFAULT_CONFIG
                        };
                        e
                    })
                    .collect();
                d
            })
            .collect();
        out
    }

    /// Checks and, unless `validate_only`, stores the changes to one topic. `replace` starts
    /// from no settings, as `AlterConfigs` does.
    fn alter(
        &self,
        sb: &SandboxId,
        kind: i8,
        name: &str,
        changes: &[(&str, i8, Option<&str>)],
        replace: bool,
        validate_only: bool,
    ) -> Result<(), (i16, String)> {
        if kind != TOPIC {
            return Err((INVALID_REQUEST, "Only topic configs can be changed".into()));
        }
        let missing = || (UNKNOWN_TOPIC_OR_PARTITION, "Unknown topic".to_string());
        let current = self.logs.config(sb, &key(name)).ok_or_else(missing)?;
        let mut set = if replace {
            Map::new()
        } else {
            overrides(&current)
        };
        for (config_name, operation, value) in changes {
            apply(&mut set, config_name, *operation, *value)?;
        }
        if !validate_only {
            self.logs
                .configure(sb, &key(name), |c| *c = config(set))
                .map_err(|_| missing())?;
        }
        Ok(())
    }

    pub(crate) fn alter_configs(
        &self,
        sb: &SandboxId,
        r: AlterConfigsRequest,
    ) -> AlterConfigsResponse {
        let mut out = AlterConfigsResponse::default();
        out.responses = r
            .resources
            .into_iter()
            .map(|res| {
                let changes: Vec<_> = res
                    .configs
                    .iter()
                    .map(|c| (c.name.as_str(), SET, c.value.as_deref()))
                    .collect();
                let done = self.alter(
                    sb,
                    res.resource_type,
                    &res.resource_name,
                    &changes,
                    true,
                    r.validate_only,
                );
                let mut o = AlterConfigsResourceResponse::default();
                o.resource_type = res.resource_type;
                o.resource_name = res.resource_name.clone();
                if let Err((code, why)) = done {
                    o.error_code = code;
                    o.error_message = Some(s(&why));
                }
                o
            })
            .collect();
        out
    }

    pub(crate) fn incremental_alter_configs(
        &self,
        sb: &SandboxId,
        r: IncrementalAlterConfigsRequest,
    ) -> IncrementalAlterConfigsResponse {
        let mut out = IncrementalAlterConfigsResponse::default();
        out.responses = r
            .resources
            .into_iter()
            .map(|res| {
                let changes: Vec<_> = res
                    .configs
                    .iter()
                    .map(|c| (c.name.as_str(), c.config_operation, c.value.as_deref()))
                    .collect();
                let done = self.alter(
                    sb,
                    res.resource_type,
                    &res.resource_name,
                    &changes,
                    false,
                    r.validate_only,
                );
                let mut o = IncrementalResponse::default();
                o.resource_type = res.resource_type;
                o.resource_name = res.resource_name.clone();
                if let Err((code, why)) = done {
                    o.error_code = code;
                    o.error_message = Some(s(&why));
                }
                o
            })
            .collect();
        out
    }

    fn grow(
        &self,
        sb: &SandboxId,
        name: &str,
        count: i32,
        validate_only: bool,
    ) -> Result<(), (i16, &'static str)> {
        let missing = (UNKNOWN_TOPIC_OR_PARTITION, "Unknown topic");
        if !valid_topic(name) {
            return Err(missing);
        }
        let have = self
            .logs
            .partitions(sb, &key(name))
            .map_err(|_| missing)?
            .len();
        let more = usize::try_from(count)
            .ok()
            .filter(|_| count <= MAX_PARTITIONS)
            .and_then(|c| c.checked_sub(have))
            .filter(|n| *n > 0)
            .ok_or((
                INVALID_PARTITIONS,
                "The partition count can only be increased",
            ))?;
        if !validate_only {
            self.logs
                .add_partitions(sb, &key(name), vec![Value::Null; more])
                .map_err(|_| missing)?;
        }
        Ok(())
    }

    pub(crate) fn create_partitions(
        &self,
        sb: &SandboxId,
        r: CreatePartitionsRequest,
    ) -> CreatePartitionsResponse {
        let mut out = CreatePartitionsResponse::default();
        out.results = r
            .topics
            .into_iter()
            .map(|t| {
                let done = self.grow(sb, &t.name.0, t.count, r.validate_only);
                let mut o = CreatePartitionsTopicResult::default();
                o.error_code = NONE;
                if let Err((code, why)) = done {
                    o.error_code = code;
                    o.error_message = Some(s(why));
                }
                o.name = t.name;
                o
            })
            .collect();
        out
    }
}
