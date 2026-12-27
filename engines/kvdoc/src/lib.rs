#![forbid(unsafe_code)]
//! Key-value and document items shared by every table and document facade. A container holds
//! records addressed by a partition key and an optional sort key, kept in key order. Facades
//! encode their documents, compute secondary-index keys and expiry times, and evaluate their
//! own condition languages inside [`KvdocEngine::write`], which applies a batch of writes
//! atomically: every write sees the current record, and none is applied unless all succeed.
//! Containers with a stream enabled record every change in order.

use mcle_sdk::{CloudError, Host, SandboxId, Store};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::sync::Mutex;
use time::OffsetDateTime;

const ITEMS: &str = "kvdoc-items";
const STREAMS: &str = "kvdoc-streams";
const CONTAINERS: &str = "kvdoc-containers";
const SEP: char = '\u{1}';
/// How long change records are kept, as in DynamoDB Streams.
const RETENTION_SECS: i64 = 24 * 3600;

static WRITE: Mutex<()> = Mutex::new(());

/// A key value. Strings and binaries order by bytes; numbers numerically.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Key {
    S(String),
    /// A decimal number as written, e.g. `-12.50`.
    N(String),
    B(Vec<u8>),
}

impl PartialEq for Key {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for Key {}

impl PartialOrd for Key {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Key {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Key::S(a), Key::S(b)) => a.as_bytes().cmp(b.as_bytes()),
            (Key::N(a), Key::N(b)) => cmp_decimal(a, b),
            (Key::B(a), Key::B(b)) => a.cmp(b),
            _ => self.rank().cmp(&other.rank()),
        }
    }
}

impl Key {
    fn rank(&self) -> u8 {
        match self {
            Key::S(_) => 0,
            Key::N(_) => 1,
            Key::B(_) => 2,
        }
    }

    /// Whether a string or binary key starts with `prefix` of the same type.
    pub fn starts_with(&self, prefix: &Key) -> bool {
        match (self, prefix) {
            (Key::S(a), Key::S(b)) => a.starts_with(b.as_str()),
            (Key::B(a), Key::B(b)) => a.starts_with(b),
            _ => false,
        }
    }

    fn encode(&self) -> String {
        let (t, bytes): (char, &[u8]) = match self {
            Key::S(s) => ('S', s.as_bytes()),
            Key::N(n) => ('N', n.as_bytes()),
            Key::B(b) => ('B', b),
        };
        let mut out = String::with_capacity(1 + bytes.len() * 2);
        out.push(t);
        for b in bytes {
            out.push_str(&format!("{b:02x}"));
        }
        out
    }
}

/// Splits a decimal into sign, digits with the decimal point removed, and the position of
/// the point, with leading and trailing zeros dropped.
fn decimal(s: &str) -> (bool, Vec<u8>, i64) {
    let s = s.trim();
    let (neg, s) = match s.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, s.strip_prefix('+').unwrap_or(s)),
    };
    let (mantissa, exp) = match s.find(['e', 'E']) {
        Some(i) => (&s[..i], s[i + 1..].parse::<i64>().unwrap_or(0)),
        None => (s, 0),
    };
    let (int, frac) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let mut digits: Vec<u8> = int.bytes().chain(frac.bytes()).map(|b| b - b'0').collect();
    let mut point = int.len() as i64 + exp;
    while digits.first() == Some(&0) {
        digits.remove(0);
        point -= 1;
    }
    while digits.last() == Some(&0) {
        digits.pop();
    }
    if digits.is_empty() {
        return (false, digits, 0);
    }
    (neg, digits, point)
}

/// Compares two decimal numbers without losing precision.
pub fn cmp_decimal(a: &str, b: &str) -> Ordering {
    let (an, ad, ap) = decimal(a);
    let (bn, bd, bp) = decimal(b);
    let sign = |neg: bool, d: &[u8]| -> i8 {
        match (d.is_empty(), neg) {
            (true, _) => 0,
            (false, true) => -1,
            (false, false) => 1,
        }
    };
    let (sa, sb) = (sign(an, &ad), sign(bn, &bd));
    if sa != sb || sa == 0 {
        return sa.cmp(&sb);
    }
    let magnitude = ap.cmp(&bp).then_with(|| ad.cmp(&bd));
    if sa < 0 {
        magnitude.reverse()
    } else {
        magnitude
    }
}

/// A stored record.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Record {
    pub pk: Key,
    #[serde(default)]
    pub sk: Option<Key>,
    pub doc: Value,
    /// `(partition key, sort key)` under each secondary index the record appears in.
    #[serde(default)]
    pub index: BTreeMap<String, (Key, Option<Key>)>,
    /// Unix seconds after which the record may be removed.
    #[serde(default)]
    pub expires: Option<i64>,
    /// Starts at 1 and grows with every write.
    pub version: u64,
    #[serde(with = "time::serde::rfc3339")]
    pub modified: OffsetDateTime,
}

impl Record {
    /// Approximate stored size in bytes.
    pub fn size(&self) -> usize {
        serde_json::to_vec(&self.doc).map(|v| v.len()).unwrap_or(0)
    }

    fn index_key(&self, index: Option<&str>) -> Option<(&Key, Option<&Key>)> {
        match index {
            None => Some((&self.pk, self.sk.as_ref())),
            Some(i) => self.index.get(i).map(|(p, s)| (p, s.as_ref())),
        }
    }
}

/// What a write does to its record.
pub enum Change {
    Put {
        doc: Value,
        index: BTreeMap<String, (Key, Option<Key>)>,
        expires: Option<i64>,
    },
    Delete,
    /// Leaves the record as it is, e.g. a condition check.
    Keep,
}

/// Decides a write from the current record, or refuses it.
pub type Decide<'a, E> = Box<dyn FnOnce(Option<&Record>) -> Result<Change, E> + 'a>;

pub struct Write<'a, E> {
    pub container: String,
    pub pk: Key,
    pub sk: Option<Key>,
    pub decide: Decide<'a, E>,
}

/// The outcome of one write of a batch.
#[derive(Clone, Debug)]
pub struct Written {
    pub old: Option<Record>,
    pub new: Option<Record>,
}

#[derive(Debug)]
pub enum WriteError<E> {
    /// Write `n` of the batch refused.
    Refused(usize, E),
    /// Two writes of one batch address the same record.
    Duplicate(usize),
    Store(CloudError),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChangeKind {
    Insert,
    Modify,
    Remove,
}

/// One entry of a container's change stream.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ChangeRecord {
    /// Increases by one per change, per container.
    pub seq: u64,
    pub kind: ChangeKind,
    pub pk: Key,
    #[serde(default)]
    pub sk: Option<Key>,
    #[serde(default)]
    pub old: Option<Value>,
    #[serde(default)]
    pub new: Option<Value>,
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
    /// Removed because it expired, not by a caller.
    #[serde(default)]
    pub expired: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Container {
    #[serde(default)]
    stream: bool,
    /// Last sequence number used.
    #[serde(default)]
    seq: u64,
    /// Sequence numbers start above this after the stream is (re-)enabled.
    #[serde(default)]
    stream_start: u64,
    /// Containers every change here is also applied to.
    #[serde(default)]
    peers: Vec<String>,
}

pub struct KvdocEngine {
    items: Store<Record>,
    streams: Store<ChangeRecord>,
    containers: Store<Container>,
    host: Host,
}

fn item_key(container: &str, pk: &Key, sk: Option<&Key>) -> String {
    let sk = sk.map(Key::encode).unwrap_or_default();
    format!("{container}{SEP}{}{SEP}{sk}", pk.encode())
}

/// Bounds on the sort key of a query.
#[derive(Clone, Debug, Default)]
pub enum Range {
    #[default]
    All,
    Eq(Key),
    Lt(Key),
    Le(Key),
    Gt(Key),
    Ge(Key),
    Between(Key, Key),
    Prefix(Key),
}

impl Range {
    pub fn contains(&self, k: Option<&Key>) -> bool {
        let Some(k) = k else {
            return matches!(self, Range::All);
        };
        match self {
            Range::All => true,
            Range::Eq(x) => k == x,
            Range::Lt(x) => k < x,
            Range::Le(x) => k <= x,
            Range::Gt(x) => k > x,
            Range::Ge(x) => k >= x,
            Range::Between(a, b) => a <= k && k <= b,
            Range::Prefix(p) => k.starts_with(p),
        }
    }
}

impl KvdocEngine {
    pub fn new(host: &Host) -> Self {
        Self {
            items: Store::new(host.state.clone(), ITEMS),
            streams: Store::new(host.state.clone(), STREAMS),
            containers: Store::new(host.state.clone(), CONTAINERS),
            host: host.clone(),
        }
    }

    fn now(&self) -> OffsetDateTime {
        self.host.clock.now()
    }

    pub fn get(
        &self,
        sb: &SandboxId,
        container: &str,
        pk: &Key,
        sk: Option<&Key>,
    ) -> Option<Record> {
        self.items.get(sb, &item_key(container, pk, sk))
    }

    /// Every record, in partition then sort key order.
    pub fn all(&self, sb: &SandboxId, container: &str) -> Vec<Record> {
        let mut v: Vec<Record> = self
            .items
            .list(sb, &format!("{container}{SEP}"))
            .into_iter()
            .map(|(_, r)| r)
            .collect();
        v.sort_by(|a, b| a.pk.cmp(&b.pk).then_with(|| a.sk.cmp(&b.sk)));
        v
    }

    /// The records of one partition of the table or of a secondary index, in sort key order
    /// (ties under an index broken by the table keys), with the sort key in `range`.
    pub fn partition(
        &self,
        sb: &SandboxId,
        container: &str,
        index: Option<&str>,
        pk: &Key,
        range: &Range,
    ) -> Vec<Record> {
        let mut v: Vec<Record> = self
            .all(sb, container)
            .into_iter()
            .filter(|r| {
                r.index_key(index)
                    .is_some_and(|(p, s)| p == pk && range.contains(s))
            })
            .collect();
        v.sort_by(|a, b| {
            let (ka, kb) = (a.index_key(index), b.index_key(index));
            ka.map(|k| k.1)
                .cmp(&kb.map(|k| k.1))
                .then_with(|| a.pk.cmp(&b.pk))
                .then_with(|| a.sk.cmp(&b.sk))
        });
        v
    }

    /// Every record under an index (or the table), ordered by the index's keys.
    pub fn scan(&self, sb: &SandboxId, container: &str, index: Option<&str>) -> Vec<Record> {
        let mut v: Vec<Record> = self
            .all(sb, container)
            .into_iter()
            .filter(|r| r.index_key(index).is_some())
            .collect();
        v.sort_by(|a, b| {
            a.index_key(index)
                .cmp(&b.index_key(index))
                .then_with(|| a.pk.cmp(&b.pk))
                .then_with(|| a.sk.cmp(&b.sk))
        });
        v
    }

    /// `(record count, approximate bytes)`.
    pub fn stats(&self, sb: &SandboxId, container: &str) -> (usize, usize) {
        let all = self.all(sb, container);
        (all.len(), all.iter().map(Record::size).sum())
    }

    /// Applies every write of the batch, or none.
    pub fn write<E>(
        &self,
        sb: &SandboxId,
        writes: Vec<Write<'_, E>>,
    ) -> Result<Vec<Written>, WriteError<E>> {
        let _g = WRITE.lock();
        let keys: Vec<String> = writes
            .iter()
            .map(|w| item_key(&w.container, &w.pk, w.sk.as_ref()))
            .collect();
        for (i, k) in keys.iter().enumerate() {
            if keys[..i].contains(k) {
                return Err(WriteError::Duplicate(i));
            }
        }
        self.apply(sb, writes, keys)
    }

    /// Like [`write`](Self::write), but a record may be written more than once: each write
    /// sees the record as the batch's earlier writes left it.
    pub fn write_sequential<E>(
        &self,
        sb: &SandboxId,
        writes: Vec<Write<'_, E>>,
    ) -> Result<Vec<Written>, WriteError<E>> {
        let _g = WRITE.lock();
        let keys: Vec<String> = writes
            .iter()
            .map(|w| item_key(&w.container, &w.pk, w.sk.as_ref()))
            .collect();
        self.apply(sb, writes, keys)
    }

    fn apply<E>(
        &self,
        sb: &SandboxId,
        writes: Vec<Write<'_, E>>,
        keys: Vec<String>,
    ) -> Result<Vec<Written>, WriteError<E>> {
        let now = self.now();
        let mut pending: BTreeMap<String, Option<Record>> = BTreeMap::new();
        let mut planned = Vec::with_capacity(writes.len());
        for (i, (w, key)) in writes.into_iter().zip(&keys).enumerate() {
            let old = match pending.get(key) {
                Some(r) => r.clone(),
                None => self.items.get(sb, key),
            };
            let change = (w.decide)(old.as_ref()).map_err(|e| WriteError::Refused(i, e))?;
            let new = match change {
                Change::Put {
                    doc,
                    index,
                    expires,
                } => Some(Record {
                    pk: w.pk,
                    sk: w.sk,
                    doc,
                    index,
                    expires,
                    version: old.as_ref().map_or(1, |o| o.version + 1),
                    modified: now,
                }),
                Change::Delete => None,
                Change::Keep => {
                    planned.push((w.container, key.clone(), old.clone(), old, false));
                    continue;
                }
            };
            pending.insert(key.clone(), new.clone());
            planned.push((w.container, key.clone(), old, new, true));
        }
        let mut out = Vec::with_capacity(planned.len());
        for (container, key, old, new, changed) in planned {
            if changed {
                match &new {
                    Some(r) => self.items.put(sb, &key, r).map_err(WriteError::Store)?,
                    None => {
                        self.items.delete(sb, &key);
                    }
                }
                if old.is_some() || new.is_some() {
                    self.record(sb, &container, old.as_ref(), new.as_ref(), false);
                    self.replicate(sb, &container, &key, new.as_ref())
                        .map_err(WriteError::Store)?;
                }
            }
            out.push(Written { old, new });
        }
        Ok(out)
    }

    /// Applies a change of `container`'s record at `key` to its peers. A peer's stream shows the
    /// change as an ordinary write, never as an expiry.
    fn replicate(
        &self,
        sb: &SandboxId,
        container: &str,
        key: &str,
        new: Option<&Record>,
    ) -> Result<(), CloudError> {
        let peers = self.containers.get(sb, container).unwrap_or_default().peers;
        let Some(suffix) = key.strip_prefix(container) else {
            return Ok(());
        };
        for peer in peers {
            let key = format!("{peer}{suffix}");
            let old = self.items.get(sb, &key);
            match new {
                Some(r) => self.items.put(sb, &key, r)?,
                None => {
                    self.items.delete(sb, &key);
                }
            }
            if old.is_some() || new.is_some() {
                self.record(sb, &peer, old.as_ref(), new, false);
            }
        }
        Ok(())
    }

    /// Keeps `replica` and `source`, and every container already linked to `source`, in step:
    /// `replica` receives the records `source` holds now, without stream records, and from then
    /// on a change to any of them is applied to all, atomically with the write that made it.
    pub fn link(&self, sb: &SandboxId, source: &str, replica: &str) -> Result<(), CloudError> {
        let _g = WRITE.lock();
        let prefix = format!("{source}{SEP}");
        for (key, r) in self.items.list(sb, &prefix) {
            let suffix = &key[source.len()..];
            self.items.put(sb, &format!("{replica}{suffix}"), &r)?;
        }
        let mut group = self.containers.get(sb, source).unwrap_or_default().peers;
        group.push(source.to_string());
        group.retain(|c| c != replica);
        group.push(replica.to_string());
        self.set_peers(sb, &group)
    }

    fn set_peers(&self, sb: &SandboxId, group: &[String]) -> Result<(), CloudError> {
        for member in group {
            let mut c = self.containers.get(sb, member).unwrap_or_default();
            c.peers = group.iter().filter(|p| *p != member).cloned().collect();
            self.containers.put(sb, member, &c)?;
        }
        Ok(())
    }

    /// Takes `container` out of its group; it keeps its records.
    pub fn unlink(&self, sb: &SandboxId, container: &str) -> Result<(), CloudError> {
        let _g = WRITE.lock();
        self.detach(sb, container)
    }

    fn detach(&self, sb: &SandboxId, container: &str) -> Result<(), CloudError> {
        let Some(mut c) = self.containers.get(sb, container) else {
            return Ok(());
        };
        let rest = std::mem::take(&mut c.peers);
        if rest.is_empty() {
            return Ok(());
        }
        self.containers.put(sb, container, &c)?;
        self.set_peers(sb, &rest)
    }

    /// Recomputes every record's index keys and expiry, without recording changes.
    pub fn reindex(
        &self,
        sb: &SandboxId,
        container: &str,
        f: impl Fn(&Record) -> (BTreeMap<String, (Key, Option<Key>)>, Option<i64>),
    ) -> Result<(), CloudError> {
        let _g = WRITE.lock();
        for (key, mut r) in self.items.list(sb, &format!("{container}{SEP}")) {
            let (index, expires) = f(&r);
            r.index = index;
            r.expires = expires;
            self.items.put(sb, &key, &r)?;
        }
        Ok(())
    }

    /// Removes records whose expiry time has passed and returns them.
    pub fn expire(&self, sb: &SandboxId, container: &str) -> Vec<Record> {
        let now = self.now().unix_timestamp();
        let _g = WRITE.lock();
        let mut gone = Vec::new();
        for (key, r) in self.items.list(sb, &format!("{container}{SEP}")) {
            if r.expires.is_some_and(|t| t <= now) {
                self.items.delete(sb, &key);
                self.record(sb, container, Some(&r), None, true);
                let _ = self.replicate(sb, container, &key, None);
                gone.push(r);
            }
        }
        gone
    }

    /// Removes a container's records and stream.
    pub fn drop_container(&self, sb: &SandboxId, container: &str) {
        let _g = WRITE.lock();
        let _ = self.detach(sb, container);
        for (key, _) in self.items.list(sb, &format!("{container}{SEP}")) {
            self.items.delete(sb, &key);
        }
        for (key, _) in self.streams.list(sb, &format!("{container}{SEP}")) {
            self.streams.delete(sb, &key);
        }
        self.containers.delete(sb, container);
    }

    /// Turns a container's change stream on or off. Turning it on starts a new stream that
    /// holds only later changes; the first sequence number it will use is returned.
    pub fn set_stream(&self, sb: &SandboxId, container: &str, on: bool) -> Result<u64, CloudError> {
        let _g = WRITE.lock();
        let mut c = self.containers.get(sb, container).unwrap_or_default();
        if on && !c.stream {
            c.stream_start = c.seq;
        }
        c.stream = on;
        self.containers.put(sb, container, &c)?;
        Ok(c.stream_start + 1)
    }

    /// Change records with a sequence number above `after`, oldest first.
    pub fn changes(
        &self,
        sb: &SandboxId,
        container: &str,
        after: u64,
        limit: usize,
    ) -> Vec<ChangeRecord> {
        let mut v: Vec<ChangeRecord> = self
            .streams
            .list(sb, &format!("{container}{SEP}"))
            .into_iter()
            .map(|(_, r)| r)
            .filter(|r| r.seq > after)
            .collect();
        v.sort_by_key(|r| r.seq);
        v.truncate(limit);
        v
    }

    /// `(first, last)` sequence numbers the stream holds; `None` when it holds none.
    pub fn stream_bounds(&self, sb: &SandboxId, container: &str) -> Option<(u64, u64)> {
        let seqs: Vec<u64> = self
            .streams
            .list(sb, &format!("{container}{SEP}"))
            .into_iter()
            .map(|(_, r)| r.seq)
            .collect();
        Some((*seqs.iter().min()?, *seqs.iter().max()?))
    }

    fn record(
        &self,
        sb: &SandboxId,
        container: &str,
        old: Option<&Record>,
        new: Option<&Record>,
        expired: bool,
    ) {
        let mut c = self.containers.get(sb, container).unwrap_or_default();
        c.seq += 1;
        if c.stream {
            let at = self.now();
            let (pk, sk) = match new.or(old) {
                Some(r) => (r.pk.clone(), r.sk.clone()),
                None => return,
            };
            let kind = match (old, new) {
                (None, _) => ChangeKind::Insert,
                (_, None) => ChangeKind::Remove,
                _ => ChangeKind::Modify,
            };
            let rec = ChangeRecord {
                seq: c.seq,
                kind,
                pk,
                sk,
                old: old.map(|r| r.doc.clone()),
                new: new.map(|r| r.doc.clone()),
                at,
                expired,
            };
            let _ = self
                .streams
                .put(sb, &format!("{container}{SEP}{:020}", c.seq), &rec);
            let cutoff = at.unix_timestamp() - RETENTION_SECS;
            for (k, r) in self.streams.list(sb, &format!("{container}{SEP}")) {
                if r.at.unix_timestamp() < cutoff {
                    self.streams.delete(sb, &k);
                }
            }
        }
        let _ = self.containers.put(sb, container, &c);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn engine() -> KvdocEngine {
        let host = mcle_core::build_host(&mcle_core::CoreOptions {
            clock: "fixed:2026-01-01T00:00:00Z".into(),
            ..Default::default()
        })
        .unwrap();
        KvdocEngine::new(&host)
    }

    fn put<'a>(pk: &str, sk: Option<Key>, doc: Value) -> Write<'a, String> {
        Write {
            container: "t".into(),
            pk: Key::S(pk.into()),
            sk,
            decide: Box::new(move |_| {
                Ok(Change::Put {
                    doc,
                    index: BTreeMap::new(),
                    expires: None,
                })
            }),
        }
    }

    // verifies(L2)
    #[test]
    fn numbers_order_numerically() {
        let mut v = [
            "10",
            "-1.5",
            "2",
            "1e1",
            "0.000",
            "-10",
            "3.14159265358979323846264338",
        ];
        v.sort_by(|a, b| cmp_decimal(a, b));
        assert_eq!(
            v,
            [
                "-10",
                "-1.5",
                "0.000",
                "2",
                "3.14159265358979323846264338",
                "10",
                "1e1"
            ]
        );
        assert_eq!(cmp_decimal("10", "1e1"), Ordering::Equal);
    }

    // verifies(L2)
    #[test]
    fn sequential_batches_see_earlier_writes() {
        let e = engine();
        let sb = SandboxId::default();
        let bump = |v: i64| Write::<String> {
            container: "t".into(),
            pk: Key::S("k".into()),
            sk: None,
            decide: Box::new(move |old| {
                let n = old.map_or(0, |r| r.doc["n"].as_i64().unwrap_or(0));
                Ok(Change::Put {
                    doc: json!({"n": n + v}),
                    index: BTreeMap::new(),
                    expires: None,
                })
            }),
        };
        assert!(matches!(
            e.write(&sb, vec![bump(1), bump(2)]),
            Err(WriteError::Duplicate(1))
        ));
        let out = e.write_sequential(&sb, vec![bump(1), bump(2)]).unwrap();
        assert_eq!(out[1].old.as_ref().unwrap().doc["n"], 1);
        assert_eq!(
            e.get(&sb, "t", &Key::S("k".into()), None).unwrap().doc["n"],
            3
        );
    }

    // verifies(L2)
    #[test]
    fn linked_containers_stay_in_step_until_unlinked() {
        let e = engine();
        let sb = SandboxId::default();
        let in_c = |c: &str, pk: &str| {
            let mut w = put(pk, None, json!({"in": c}));
            w.container = c.into();
            w
        };
        e.write(&sb, vec![in_c("a", "old")]).unwrap();
        e.set_stream(&sb, "b", true).unwrap();
        e.link(&sb, "a", "b").unwrap();
        e.link(&sb, "b", "c").unwrap();
        assert!(e.changes(&sb, "b", 0, 10).is_empty());
        assert_eq!(e.all(&sb, "c").len(), 1);
        e.write(&sb, vec![in_c("c", "new")]).unwrap();
        for container in ["a", "b", "c"] {
            assert_eq!(e.all(&sb, container).len(), 2, "{container}");
        }
        assert_eq!(e.changes(&sb, "b", 0, 10).len(), 1);
        e.drop_container(&sb, "a");
        e.unlink(&sb, "c").unwrap();
        e.write(&sb, vec![in_c("b", "last")]).unwrap();
        assert_eq!(e.all(&sb, "c").len(), 2);
        assert!(e.all(&sb, "a").is_empty());
    }

    // verifies(L2)
    #[test]
    fn batches_are_atomic_and_streams_record_changes() {
        let e = engine();
        let sb = SandboxId::default();
        e.set_stream(&sb, "t", true).unwrap();
        e.write(
            &sb,
            vec![
                put("a", Some(Key::N("2".into())), json!({"v": 2})),
                put("a", Some(Key::N("10".into())), json!({"v": 10})),
            ],
        )
        .unwrap();
        let refused = e.write(
            &sb,
            vec![
                put("b", None, json!({})),
                Write {
                    container: "t".into(),
                    pk: Key::S("a".into()),
                    sk: Some(Key::N("2".into())),
                    decide: Box::new(|old| match old {
                        Some(_) => Err("exists".to_string()),
                        None => Ok(Change::Keep),
                    }),
                },
            ],
        );
        assert!(matches!(refused, Err(WriteError::Refused(1, _))));
        assert!(e.get(&sb, "t", &Key::S("b".into()), None).is_none());
        let part = e.partition(
            &sb,
            "t",
            None,
            &Key::S("a".into()),
            &Range::Gt(Key::N("3".into())),
        );
        assert_eq!(part.len(), 1);
        assert_eq!(part[0].doc["v"], 10);
        let changes = e.changes(&sb, "t", 0, 10);
        assert_eq!(changes.len(), 2);
        assert!(changes.iter().all(|c| c.kind == ChangeKind::Insert));
        let dup = e.write(
            &sb,
            vec![put("c", None, json!({})), put("c", None, json!({}))],
        );
        assert!(matches!(dup, Err(WriteError::Duplicate(1))));
    }
}
