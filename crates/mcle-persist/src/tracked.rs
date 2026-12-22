//! The state store behind `--state-dir`: it counts changes, and copies out a consistent view
//! by cloning keys and reference counts, so saving never serialises while holding the lock.

use crate::FORMAT;
use mcle_sdk::host::StatePartition;
use mcle_sdk::{SandboxId, StateStore};
use serde::ser::{SerializeMap, SerializeSeq};
use serde::{Serialize, Serializer};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

type Key = (String, SandboxId);
type Entries = BTreeMap<String, Arc<Value>>;

#[derive(Debug, Default)]
pub struct TrackedStore {
    parts: RwLock<HashMap<Key, Entries>>,
    changes: AtomicU64,
}

impl TrackedStore {
    fn read(&self) -> std::sync::RwLockReadGuard<'_, HashMap<Key, Entries>> {
        self.parts.read().unwrap_or_else(|p| p.into_inner())
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, HashMap<Key, Entries>> {
        self.parts.write().unwrap_or_else(|p| p.into_inner())
    }

    fn changed(&self) {
        self.changes.fetch_add(1, Ordering::Release);
    }

    /// Grows with every change to the stored values; rewriting an equal value is not one.
    pub fn changes(&self) -> u64 {
        self.changes.load(Ordering::Acquire)
    }

    /// A point-in-time view, and the change count it corresponds to.
    pub fn freeze(&self) -> (Frozen, u64) {
        let (mut parts, at) = {
            let g = self.read();
            let parts: Vec<(Key, Entries)> = g
                .iter()
                .filter(|(_, m)| !m.is_empty())
                .map(|(k, m)| (k.clone(), m.clone()))
                .collect();
            (parts, self.changes())
        };
        parts.sort_by(|a, b| a.0.cmp(&b.0));
        (Frozen(parts), at)
    }
}

pub struct Frozen(Vec<(Key, Entries)>);

impl Frozen {
    /// The `mcle-state/v1` document. `host` is an extra field that readers of the format ignore.
    pub fn to_json(&self, host: &Value) -> Result<Vec<u8>, serde_json::Error> {
        #[derive(Serialize)]
        struct Doc<'a> {
            format: &'a str,
            mcle_version: &'a str,
            partitions: &'a Frozen,
            host: &'a Value,
        }
        serde_json::to_vec(&Doc {
            format: FORMAT,
            mcle_version: env!("CARGO_PKG_VERSION"),
            partitions: self,
            host,
        })
    }
}

impl Serialize for Frozen {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        struct Part<'a>(&'a Key, &'a Entries);
        struct Map<'a>(&'a Entries);
        impl Serialize for Map<'_> {
            fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                let mut m = s.serialize_map(Some(self.0.len()))?;
                for (k, v) in self.0 {
                    m.serialize_entry(k, v.as_ref())?;
                }
                m.end()
            }
        }
        impl Serialize for Part<'_> {
            fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                let mut m = s.serialize_map(Some(3))?;
                m.serialize_entry("ns", &self.0 .0)?;
                m.serialize_entry("sandbox", &self.0 .1)?;
                m.serialize_entry("entries", &Map(self.1))?;
                m.end()
            }
        }
        let mut seq = s.serialize_seq(Some(self.0.len()))?;
        for (k, m) in &self.0 {
            seq.serialize_element(&Part(k, m))?;
        }
        seq.end()
    }
}

impl StateStore for TrackedStore {
    fn get(&self, ns: &str, sb: &SandboxId, key: &str) -> Option<Value> {
        let v = self
            .read()
            .get(&(ns.to_string(), sb.clone()))
            .and_then(|m| m.get(key).cloned());
        v.map(Arc::unwrap_or_clone)
    }

    fn put(&self, ns: &str, sb: &SandboxId, key: &str, value: Value) -> Option<Value> {
        let old = {
            let mut g = self.write();
            let m = g.entry((ns.to_string(), sb.clone())).or_default();
            if let Some(same) = m.get(key).filter(|v| ***v == value) {
                return Some(Value::clone(same));
            }
            let old = m.insert(key.to_string(), Arc::new(value));
            self.changed();
            old
        };
        old.map(Arc::unwrap_or_clone)
    }

    fn insert_new(&self, ns: &str, sb: &SandboxId, key: &str, value: Value) -> bool {
        let mut g = self.write();
        let m = g.entry((ns.to_string(), sb.clone())).or_default();
        if m.contains_key(key) {
            return false;
        }
        m.insert(key.to_string(), Arc::new(value));
        self.changed();
        true
    }

    fn delete(&self, ns: &str, sb: &SandboxId, key: &str) -> Option<Value> {
        let old = {
            let mut g = self.write();
            let old = g
                .get_mut(&(ns.to_string(), sb.clone()))
                .and_then(|m| m.remove(key));
            if old.is_some() {
                self.changed();
            }
            old
        };
        old.map(Arc::unwrap_or_clone)
    }

    fn list(&self, ns: &str, sb: &SandboxId, prefix: &str) -> Vec<(String, Value)> {
        let hits: Vec<(String, Arc<Value>)> = self
            .read()
            .get(&(ns.to_string(), sb.clone()))
            .map(|m| {
                m.range(prefix.to_string()..)
                    .take_while(|(k, _)| k.starts_with(prefix))
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect()
            })
            .unwrap_or_default();
        hits.into_iter()
            .map(|(k, v)| (k, Value::clone(&v)))
            .collect()
    }

    fn reset(&self, sandbox: Option<&SandboxId>) {
        let mut g = self.write();
        let before = g.values().filter(|m| !m.is_empty()).count();
        match sandbox {
            Some(sb) => g.retain(|(_, s), _| s != sb),
            None => g.clear(),
        }
        if g.values().filter(|m| !m.is_empty()).count() != before {
            self.changed();
        }
    }

    fn export(&self) -> Vec<StatePartition> {
        self.freeze()
            .0
             .0
            .into_iter()
            .map(|((ns, sandbox), m)| StatePartition {
                ns,
                sandbox,
                entries: m.into_iter().map(|(k, v)| (k, Value::clone(&v))).collect(),
            })
            .collect()
    }

    fn import(&self, parts: Vec<StatePartition>) {
        let parts: HashMap<Key, Entries> = parts
            .into_iter()
            .map(|p| {
                let entries = p.entries.into_iter().map(|(k, v)| (k, Arc::new(v)));
                ((p.ns, p.sandbox), entries.collect())
            })
            .collect();
        let mut g = self.write();
        *g = parts;
        self.changed();
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use mcle_core::store::MemoryStateStore;
    use serde_json::json;

    fn exercise(s: &dyn StateStore) {
        let a = SandboxId("a".into());
        let b = SandboxId("b".into());
        assert!(s.insert_new("ns", &a, "x/1", json!(1)));
        assert!(!s.insert_new("ns", &a, "x/1", json!(2)));
        assert_eq!(s.put("ns", &a, "x/2", json!(2)), None);
        assert_eq!(s.put("ns", &a, "x/2", json!(3)), Some(json!(2)));
        s.put("ns", &a, "y/1", json!(3));
        s.put("ns", &b, "x/1", json!(9));
        assert_eq!(s.list("ns", &a, "x/").len(), 2);
        assert_eq!(s.delete("ns", &a, "y/1"), Some(json!(3)));
        s.reset(Some(&b));
        assert_eq!(s.get("ns", &b, "x/1"), None);
    }

    #[test]
    fn behaves_like_the_memory_store() {
        let (m, t) = (MemoryStateStore::default(), TrackedStore::default());
        exercise(&m);
        exercise(&t);
        assert_eq!(m.export(), t.export());
        let doc: Value =
            serde_json::from_slice(&t.freeze().0.to_json(&json!({})).unwrap()).unwrap();
        assert_eq!(crate::parse(doc).unwrap().partitions, m.export());
    }

    #[test]
    fn counts_only_real_changes() {
        let s = TrackedStore::default();
        let sb = SandboxId::default();
        s.put("ns", &sb, "k", json!({"a": 1}));
        let n = s.changes();
        s.put("ns", &sb, "k", json!({"a": 1}));
        s.insert_new("ns", &sb, "k", json!(0));
        s.delete("ns", &sb, "absent");
        s.reset(Some(&SandboxId("other".into())));
        s.get("ns", &sb, "k");
        assert_eq!(s.changes(), n);
        s.delete("ns", &sb, "k");
        assert!(s.changes() > n);
    }

    #[test]
    fn a_frozen_view_does_not_see_later_writes() {
        let s = TrackedStore::default();
        let sb = SandboxId::default();
        s.put("ns", &sb, "k", json!(1));
        let (view, at) = s.freeze();
        s.put("ns", &sb, "k", json!(2));
        assert!(s.changes() > at);
        let doc: Value = serde_json::from_slice(&view.to_json(&json!({})).unwrap()).unwrap();
        assert_eq!(doc["partitions"][0]["entries"]["k"], 1);
    }
}
