#![forbid(unsafe_code)]
//! Partitioned append-only logs shared by every streaming facade: records with offsets and
//! arrival times in each partition, retention by age, partitions that can be added and closed,
//! and committed offsets per consumer group. Facades keep their wire fields (shard ids, hash
//! ranges, topic configuration) in `Config::meta` and `Partition::meta`.

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use mcle_sdk::inspect::InspectedMessage;
use mcle_sdk::{CloudError, Host, SandboxId, Store};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::Mutex;
use time::{Duration, OffsetDateTime};

const NS: &str = "logs";
const RECORDS: &str = "log-records";

static WRITE: Mutex<()> = Mutex::new(());

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Config {
    /// Seconds a record is kept; `None` keeps records forever.
    pub retention: Option<u64>,
    /// Facade fields kept with the log.
    #[serde(default)]
    pub meta: Value,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            retention: Some(86_400),
            meta: Value::Null,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Partition {
    /// The earliest offset still kept.
    pub start: u64,
    /// The offset the next record gets.
    pub next: u64,
    /// A closed partition takes no more records.
    pub closed: bool,
    #[serde(default)]
    pub meta: Value,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Log {
    config: Config,
    partitions: Vec<Partition>,
    /// Committed offsets: group → partition → (offset, facade metadata).
    #[serde(default)]
    groups: BTreeMap<String, BTreeMap<u32, (u64, Value)>>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Stored {
    offset: u64,
    #[serde(default)]
    key: Option<String>,
    value: String,
    #[serde(default)]
    headers: Vec<(String, String)>,
    #[serde(with = "time::serde::rfc3339")]
    time: OffsetDateTime,
    #[serde(default)]
    meta: Value,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct NewRecord {
    pub key: Option<Vec<u8>>,
    pub value: Vec<u8>,
    pub headers: Vec<(String, Vec<u8>)>,
    /// A producer-chosen timestamp; the arrival time when absent.
    pub time: Option<OffsetDateTime>,
    pub meta: Value,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Record {
    pub partition: u32,
    pub offset: u64,
    pub key: Option<Vec<u8>>,
    pub value: Vec<u8>,
    pub headers: Vec<(String, Vec<u8>)>,
    pub time: OffsetDateTime,
    pub meta: Value,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Batch {
    pub records: Vec<Record>,
    /// The offset to read from next.
    pub next: u64,
    /// The partition's next offset when read: records up to here exist.
    pub high_watermark: u64,
    /// Arrival time of the newest record in the partition.
    pub latest_time: Option<OffsetDateTime>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum LogError {
    NoSuchLog,
    NoSuchPartition,
    /// The partition is closed to appends.
    Closed,
    /// The offset is outside the kept range.
    OffsetOutOfRange {
        start: u64,
        next: u64,
    },
    Store(String),
}

impl From<CloudError> for LogError {
    fn from(e: CloudError) -> Self {
        LogError::Store(e.message)
    }
}

fn b64(v: &[u8]) -> String {
    B64.encode(v)
}

fn unb64(s: &str) -> Vec<u8> {
    B64.decode(s).unwrap_or_default()
}

pub struct LogEngine {
    logs: Store<Log>,
    records: Store<Vec<Stored>>,
    host: Host,
}

impl LogEngine {
    pub fn new(host: &Host) -> Self {
        LogEngine {
            logs: Store::new(host.state.clone(), NS),
            records: Store::new(host.state.clone(), RECORDS),
            host: host.clone(),
        }
    }

    fn now(&self) -> OffsetDateTime {
        self.host.clock.now()
    }

    fn rkey(key: &str, p: u32) -> String {
        format!("{key}#{p}")
    }

    fn load(&self, sb: &SandboxId, key: &str) -> Result<Log, LogError> {
        self.logs.get(sb, key).ok_or(LogError::NoSuchLog)
    }

    /// Creates the log with `partitions` empty partitions, or returns false and leaves an
    /// existing one alone.
    pub fn create(
        &self,
        sb: &SandboxId,
        key: &str,
        partitions: Vec<Value>,
        config: Config,
    ) -> Result<bool, LogError> {
        let log = Log {
            config,
            partitions: partitions
                .into_iter()
                .map(|meta| Partition {
                    start: 0,
                    next: 0,
                    closed: false,
                    meta,
                })
                .collect(),
            groups: BTreeMap::new(),
        };
        Ok(self.logs.insert_new(sb, key, &log)?)
    }

    pub fn exists(&self, sb: &SandboxId, key: &str) -> bool {
        self.logs.get(sb, key).is_some()
    }

    pub fn config(&self, sb: &SandboxId, key: &str) -> Option<Config> {
        self.logs.get(sb, key).map(|l| l.config)
    }

    pub fn configure(
        &self,
        sb: &SandboxId,
        key: &str,
        f: impl FnOnce(&mut Config),
    ) -> Result<Config, LogError> {
        let _g = WRITE.lock();
        let mut l = self.load(sb, key)?;
        f(&mut l.config);
        self.logs.put(sb, key, &l)?;
        Ok(l.config)
    }

    /// Removes the log, its records and its group offsets.
    pub fn remove(&self, sb: &SandboxId, key: &str) -> bool {
        let _g = WRITE.lock();
        let Some(l) = self.logs.delete(sb, key) else {
            return false;
        };
        for p in 0..l.partitions.len() {
            self.records.delete(sb, &Self::rkey(key, p as u32));
        }
        true
    }

    /// Log keys starting with `prefix`, with their configuration, in key order.
    pub fn list(&self, sb: &SandboxId, prefix: &str) -> Vec<(String, Config)> {
        let mut all: Vec<_> = self
            .logs
            .list(sb, prefix)
            .into_iter()
            .map(|(k, l)| (k, l.config))
            .collect();
        all.sort_by(|a, b| a.0.cmp(&b.0));
        all
    }

    /// The log's partitions, with retention applied.
    pub fn partitions(&self, sb: &SandboxId, key: &str) -> Result<Vec<Partition>, LogError> {
        self.expire(sb, key)?;
        Ok(self.load(sb, key)?.partitions)
    }

    /// Adds partitions and returns the index of the first new one.
    pub fn add_partitions(
        &self,
        sb: &SandboxId,
        key: &str,
        metas: Vec<Value>,
    ) -> Result<u32, LogError> {
        let _g = WRITE.lock();
        let mut l = self.load(sb, key)?;
        let first = l.partitions.len() as u32;
        l.partitions.extend(metas.into_iter().map(|meta| Partition {
            start: 0,
            next: 0,
            closed: false,
            meta,
        }));
        self.logs.put(sb, key, &l)?;
        Ok(first)
    }

    /// Changes a partition's facade metadata or closes it.
    pub fn update_partition(
        &self,
        sb: &SandboxId,
        key: &str,
        p: u32,
        f: impl FnOnce(&mut Partition),
    ) -> Result<Partition, LogError> {
        let _g = WRITE.lock();
        let mut l = self.load(sb, key)?;
        let part = l
            .partitions
            .get_mut(p as usize)
            .ok_or(LogError::NoSuchPartition)?;
        f(part);
        let out = part.clone();
        self.logs.put(sb, key, &l)?;
        Ok(out)
    }

    fn trim(&self, cutoff: OffsetDateTime, part: &mut Partition, stored: &mut Vec<Stored>) -> bool {
        let before = stored.len();
        stored.retain(|r| r.time > cutoff);
        if stored.len() == before {
            return false;
        }
        part.start = stored.first().map_or(part.next, |r| r.offset);
        true
    }

    /// Drops records older than the retention period.
    fn expire(&self, sb: &SandboxId, key: &str) -> Result<(), LogError> {
        let _g = WRITE.lock();
        let mut l = self.load(sb, key)?;
        let Some(ret) = l.config.retention else {
            return Ok(());
        };
        let cutoff = self.now() - Duration::seconds(ret as i64);
        let mut changed = false;
        for (i, part) in l.partitions.iter_mut().enumerate() {
            let rk = Self::rkey(key, i as u32);
            let mut stored = self.records.get(sb, &rk).unwrap_or_default();
            if self.trim(cutoff, part, &mut stored) {
                self.records.put(sb, &rk, &stored)?;
                changed = true;
            }
        }
        if changed {
            self.logs.put(sb, key, &l)?;
        }
        Ok(())
    }

    /// Drops a partition's records below `offset`, which may not be past the next offset.
    pub fn delete_before(
        &self,
        sb: &SandboxId,
        key: &str,
        p: u32,
        offset: u64,
    ) -> Result<(), LogError> {
        let _g = WRITE.lock();
        let mut l = self.load(sb, key)?;
        let part = l
            .partitions
            .get_mut(p as usize)
            .ok_or(LogError::NoSuchPartition)?;
        if offset > part.next {
            return Err(LogError::OffsetOutOfRange {
                start: part.start,
                next: part.next,
            });
        }
        if offset <= part.start {
            return Ok(());
        }
        part.start = offset;
        let rk = Self::rkey(key, p);
        let mut stored = self.records.get(sb, &rk).unwrap_or_default();
        stored.retain(|r| r.offset >= offset);
        self.records.put(sb, &rk, &stored)?;
        self.logs.put(sb, key, &l)?;
        Ok(())
    }

    /// Appends records to one partition; returns their offsets and arrival time.
    pub fn append(
        &self,
        sb: &SandboxId,
        key: &str,
        p: u32,
        records: Vec<NewRecord>,
    ) -> Result<(Vec<u64>, OffsetDateTime), LogError> {
        let _g = WRITE.lock();
        let mut l = self.load(sb, key)?;
        let now = self.now();
        let retention = l.config.retention;
        let part = l
            .partitions
            .get_mut(p as usize)
            .ok_or(LogError::NoSuchPartition)?;
        if part.closed {
            return Err(LogError::Closed);
        }
        let rk = Self::rkey(key, p);
        let mut stored = self.records.get(sb, &rk).unwrap_or_default();
        if let Some(ret) = retention {
            self.trim(now - Duration::seconds(ret as i64), part, &mut stored);
        }
        let mut offsets = Vec::with_capacity(records.len());
        for r in records {
            offsets.push(part.next);
            stored.push(Stored {
                offset: part.next,
                key: r.key.as_deref().map(b64),
                value: b64(&r.value),
                headers: r.headers.iter().map(|(k, v)| (k.clone(), b64(v))).collect(),
                time: r.time.unwrap_or(now),
                meta: r.meta,
            });
            part.next += 1;
        }
        if !stored.is_empty() && part.start > stored[0].offset {
            part.start = stored[0].offset;
        }
        self.records.put(sb, &rk, &stored)?;
        self.logs.put(sb, key, &l)?;
        Ok((offsets, now))
    }

    /// Reads up to `max` records from `offset`. An offset equal to the partition's next offset
    /// returns no records; one below the kept range or above the next offset is an error.
    pub fn read(
        &self,
        sb: &SandboxId,
        key: &str,
        p: u32,
        offset: u64,
        max: usize,
    ) -> Result<Batch, LogError> {
        self.expire(sb, key)?;
        let l = self.load(sb, key)?;
        let part = l
            .partitions
            .get(p as usize)
            .ok_or(LogError::NoSuchPartition)?;
        if offset < part.start || offset > part.next {
            return Err(LogError::OffsetOutOfRange {
                start: part.start,
                next: part.next,
            });
        }
        let stored = self
            .records
            .get(sb, &Self::rkey(key, p))
            .unwrap_or_default();
        let records: Vec<Record> = stored
            .iter()
            .filter(|r| r.offset >= offset)
            .take(max)
            .map(|r| Record {
                partition: p,
                offset: r.offset,
                key: r.key.as_deref().map(unb64),
                value: unb64(&r.value),
                headers: r
                    .headers
                    .iter()
                    .map(|(k, v)| (k.clone(), unb64(v)))
                    .collect(),
                time: r.time,
                meta: r.meta.clone(),
            })
            .collect();
        let next = records.last().map_or(offset, |r| r.offset + 1);
        Ok(Batch {
            records,
            next,
            high_watermark: part.next,
            latest_time: stored.last().map(|r| r.time),
        })
    }

    /// The newest `limit` records across partitions by arrival time, oldest first, for
    /// inspection. No group offset moves and nothing is written.
    pub fn inspect(&self, sb: &SandboxId, key: &str, limit: usize) -> Vec<InspectedMessage> {
        let Some(log) = self.logs.get(sb, key) else {
            return Vec::new();
        };
        let oldest = log
            .config
            .retention
            .map(|s| self.host.clock.now() - Duration::seconds(s as i64));
        let lossy = |v: &str| String::from_utf8_lossy(&unb64(v)).into_owned();
        let mut out = Vec::new();
        for p in 0..log.partitions.len() as u32 {
            let stored = self
                .records
                .get(sb, &Self::rkey(key, p))
                .unwrap_or_default();
            let kept = stored.iter().filter(|r| oldest.is_none_or(|t| r.time > t));
            for r in kept.rev().take(limit) {
                let mut m = InspectedMessage::new(format!("{p}-{}", r.offset), unb64(&r.value));
                m.key = r.key.as_deref().map(unb64);
                m.attributes = r
                    .headers
                    .iter()
                    .map(|(k, v)| (k.clone(), lossy(v)))
                    .collect();
                m.time = Some(r.time);
                m.partition = Some(p);
                m.offset = Some(r.offset);
                out.push(m);
            }
        }
        out.sort_by_key(|m| (m.time, m.partition, m.offset));
        out.drain(..out.len().saturating_sub(limit));
        out
    }

    /// The first offset whose record arrived at or after `at`, or the next offset.
    pub fn offset_at(
        &self,
        sb: &SandboxId,
        key: &str,
        p: u32,
        at: OffsetDateTime,
    ) -> Result<u64, LogError> {
        self.expire(sb, key)?;
        let l = self.load(sb, key)?;
        let part = l
            .partitions
            .get(p as usize)
            .ok_or(LogError::NoSuchPartition)?;
        let stored = self
            .records
            .get(sb, &Self::rkey(key, p))
            .unwrap_or_default();
        Ok(stored
            .iter()
            .find(|r| r.time >= at)
            .map_or(part.next, |r| r.offset))
    }

    /// Records a group's committed offset for a partition.
    pub fn commit(
        &self,
        sb: &SandboxId,
        key: &str,
        group: &str,
        p: u32,
        offset: u64,
        meta: Value,
    ) -> Result<(), LogError> {
        let _g = WRITE.lock();
        let mut l = self.load(sb, key)?;
        if p as usize >= l.partitions.len() {
            return Err(LogError::NoSuchPartition);
        }
        l.groups
            .entry(group.to_string())
            .or_default()
            .insert(p, (offset, meta));
        self.logs.put(sb, key, &l)?;
        Ok(())
    }

    /// A group's committed offsets by partition.
    pub fn committed(
        &self,
        sb: &SandboxId,
        key: &str,
        group: &str,
    ) -> Result<BTreeMap<u32, (u64, Value)>, LogError> {
        Ok(self
            .load(sb, key)?
            .groups
            .get(group)
            .cloned()
            .unwrap_or_default())
    }

    /// Groups with committed offsets on the log.
    pub fn groups(&self, sb: &SandboxId, key: &str) -> Result<Vec<String>, LogError> {
        Ok(self.load(sb, key)?.groups.into_keys().collect())
    }

    pub fn delete_group(&self, sb: &SandboxId, key: &str, group: &str) -> Result<bool, LogError> {
        let _g = WRITE.lock();
        let mut l = self.load(sb, key)?;
        let had = l.groups.remove(group).is_some();
        self.logs.put(sb, key, &l)?;
        Ok(had)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use serde_json::json;

    const L: &str = "acct/stream";

    #[test]
    fn inspection_moves_no_cursor_and_writes_nothing() {
        let host = mcle_core::build_host(&mcle_core::CoreOptions {
            clock: "fixed:2026-01-01T00:00:00Z".into(),
            ..Default::default()
        })
        .unwrap();
        let e = LogEngine::new(&host);
        let sb = SandboxId::default();
        let cfg = Config {
            retention: Some(60),
            ..Default::default()
        };
        e.create(&sb, L, vec![Value::Null; 2], cfg).unwrap();
        let record = |v: &str| NewRecord {
            value: v.into(),
            ..Default::default()
        };
        e.append(&sb, L, 0, vec![record("old")]).unwrap();
        host.clock.advance(Duration::seconds(40));
        e.append(&sb, L, 1, vec![record("a"), record("b")]).unwrap();
        e.commit(&sb, L, "g", 1, 1, Value::Null).unwrap();
        host.clock.advance(Duration::seconds(30));
        let before = host.state.export();
        let seen: Vec<_> = e.inspect(&sb, L, 10).into_iter().map(|m| m.body).collect();
        assert_eq!(seen, [b"a".to_vec(), b"b".to_vec()]);
        assert_eq!(e.inspect(&sb, L, 1)[0].offset, Some(1));
        assert_eq!(host.state.export(), before);
        assert_eq!(e.committed(&sb, L, "g").unwrap()[&1].0, 1);
        assert!(e.inspect(&SandboxId("other".into()), L, 10).is_empty());
    }

    fn engine() -> (LogEngine, Host) {
        let host = mcle_core::build_host(&mcle_core::CoreOptions {
            clock: "fixed:2026-01-01T00:00:00Z".into(),
            ..Default::default()
        })
        .unwrap();
        (LogEngine::new(&host), host)
    }

    fn sb() -> SandboxId {
        SandboxId::default()
    }

    fn rec(v: &str) -> NewRecord {
        NewRecord {
            key: Some(b"k".to_vec()),
            value: v.as_bytes().to_vec(),
            ..Default::default()
        }
    }

    #[test]
    fn deletes_records_before_an_offset() {
        let (e, _) = engine();
        e.create(&sb(), L, vec![Value::Null], Config::default())
            .unwrap();
        e.append(&sb(), L, 0, vec![rec("a"), rec("b"), rec("c")])
            .unwrap();
        e.delete_before(&sb(), L, 0, 2).unwrap();
        assert!(matches!(
            e.read(&sb(), L, 0, 1, 10),
            Err(LogError::OffsetOutOfRange { start: 2, next: 3 })
        ));
        assert_eq!(e.read(&sb(), L, 0, 2, 10).unwrap().records[0].value, b"c");
        assert!(e.delete_before(&sb(), L, 0, 4).is_err());
        e.delete_before(&sb(), L, 0, 3).unwrap();
        assert_eq!(e.append(&sb(), L, 0, vec![rec("d")]).unwrap().0, [3]);
        assert_eq!(e.read(&sb(), L, 0, 3, 10).unwrap().records[0].value, b"d");
    }

    #[test]
    fn appends_and_reads_by_offset_and_time() {
        let (e, host) = engine();
        assert!(e
            .create(
                &sb(),
                L,
                vec![json!({"id": 0}), json!({"id": 1})],
                Config::default()
            )
            .unwrap());
        assert!(!e.create(&sb(), L, vec![], Config::default()).unwrap());
        let (o, _) = e.append(&sb(), L, 1, vec![rec("a"), rec("b")]).unwrap();
        assert_eq!(o, [0, 1]);
        host.clock.advance(Duration::seconds(10));
        let t = host.clock.now();
        e.append(&sb(), L, 1, vec![rec("c")]).unwrap();
        let b = e.read(&sb(), L, 1, 1, 10).unwrap();
        assert_eq!(
            b.records
                .iter()
                .map(|r| r.value.clone())
                .collect::<Vec<_>>(),
            [b"b".to_vec(), b"c".to_vec()]
        );
        assert_eq!((b.next, b.high_watermark), (3, 3));
        assert_eq!(b.records[0].key.as_deref(), Some(&b"k"[..]));
        assert!(e.read(&sb(), L, 1, 3, 10).unwrap().records.is_empty());
        assert_eq!(
            e.read(&sb(), L, 1, 4, 10),
            Err(LogError::OffsetOutOfRange { start: 0, next: 3 })
        );
        assert_eq!(e.offset_at(&sb(), L, 1, t).unwrap(), 2);
        assert_eq!(e.read(&sb(), L, 0, 0, 10).unwrap().high_watermark, 0);
        assert_eq!(e.read(&sb(), L, 2, 0, 10), Err(LogError::NoSuchPartition));
    }

    #[test]
    fn retention_drops_old_records_and_moves_the_start() {
        let (e, host) = engine();
        let cfg = Config {
            retention: Some(60),
            ..Default::default()
        };
        e.create(&sb(), L, vec![Value::Null], cfg).unwrap();
        e.append(&sb(), L, 0, vec![rec("old")]).unwrap();
        host.clock.advance(Duration::seconds(30));
        e.append(&sb(), L, 0, vec![rec("new")]).unwrap();
        host.clock.advance(Duration::seconds(40));
        let p = &e.partitions(&sb(), L).unwrap()[0];
        assert_eq!((p.start, p.next), (1, 2));
        assert!(matches!(
            e.read(&sb(), L, 0, 0, 10),
            Err(LogError::OffsetOutOfRange { .. })
        ));
        assert_eq!(e.read(&sb(), L, 0, 1, 10).unwrap().records.len(), 1);
    }

    #[test]
    fn partitions_close_and_grow_and_groups_commit() {
        let (e, _) = engine();
        e.create(&sb(), L, vec![Value::Null], Config::default())
            .unwrap();
        e.update_partition(&sb(), L, 0, |p| p.closed = true)
            .unwrap();
        assert_eq!(e.append(&sb(), L, 0, vec![rec("x")]), Err(LogError::Closed));
        assert_eq!(
            e.add_partitions(&sb(), L, vec![json!(1), json!(2)])
                .unwrap(),
            1
        );
        assert_eq!(e.partitions(&sb(), L).unwrap().len(), 3);
        e.commit(&sb(), L, "g", 2, 5, json!("m")).unwrap();
        assert_eq!(e.committed(&sb(), L, "g").unwrap()[&2], (5, json!("m")));
        assert_eq!(e.groups(&sb(), L).unwrap(), ["g"]);
        assert!(e.delete_group(&sb(), L, "g").unwrap());
        assert!(e.remove(&sb(), L));
        assert_eq!(e.append(&sb(), L, 0, vec![]), Err(LogError::NoSuchLog));
    }
}
