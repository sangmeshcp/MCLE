use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;
use tokio::sync::Notify;
use tokio::time::Instant;

pub const UNKNOWN_MEMBER_ID: i16 = 25;
pub const ILLEGAL_GENERATION: i16 = 22;
pub const REBALANCE_IN_PROGRESS: i16 = 27;
pub const INCONSISTENT_GROUP_PROTOCOL: i16 = 23;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Phase {
    Empty,
    Preparing,
    AwaitingSync,
    Stable,
}

struct Member {
    protocols: Vec<(String, Vec<u8>)>,
    instance: Option<String>,
    joined: bool,
    assignment: Option<Vec<u8>>,
}

struct Group {
    phase: Phase,
    generation: i32,
    leader: String,
    protocol: Option<String>,
    protocol_type: String,
    members: BTreeMap<String, Member>,
    deadline: Instant,
}

impl Group {
    fn new() -> Self {
        Group {
            phase: Phase::Empty,
            generation: 0,
            leader: String::new(),
            protocol: None,
            protocol_type: String::new(),
            members: BTreeMap::new(),
            deadline: Instant::now(),
        }
    }

    fn prepare(&mut self, timeout: Duration) {
        if self.phase != Phase::Preparing {
            self.phase = Phase::Preparing;
            self.deadline = Instant::now() + timeout;
            for m in self.members.values_mut() {
                m.joined = false;
            }
        }
    }

    fn complete(&mut self) {
        self.members.retain(|_, m| m.joined);
        if self.members.is_empty() {
            self.phase = Phase::Empty;
            self.protocol = None;
            self.leader.clear();
            self.generation += 1;
            return;
        }
        if !self.members.contains_key(&self.leader) {
            self.leader = self.members.keys().next().cloned().unwrap_or_default();
        }
        let leader = &self.members[&self.leader];
        self.protocol = leader
            .protocols
            .iter()
            .map(|(n, _)| n)
            .find(|n| {
                self.members
                    .values()
                    .all(|m| m.protocols.iter().any(|(p, _)| p == *n))
            })
            .cloned();
        for m in self.members.values_mut() {
            m.assignment = None;
        }
        self.generation += 1;
        self.phase = Phase::AwaitingSync;
    }
}

pub struct Joined {
    pub generation: i32,
    pub protocol: Option<String>,
    pub protocol_type: String,
    pub leader: String,
    pub member_id: String,
    pub members: Vec<(String, Option<String>, Vec<u8>)>,
}

pub struct JoinRequest {
    pub member_id: String,
    pub instance: Option<String>,
    pub protocol_type: String,
    pub protocols: Vec<(String, Vec<u8>)>,
    pub rebalance_timeout: Duration,
}

pub struct Coordinator {
    groups: Mutex<HashMap<(String, String), Group>>,
    changed: Notify,
    ids: AtomicU64,
}

type Key = (String, String);

impl Coordinator {
    pub fn new() -> Self {
        Coordinator {
            groups: Mutex::new(HashMap::new()),
            changed: Notify::new(),
            ids: AtomicU64::new(1),
        }
    }

    fn with<R>(&self, k: &Key, f: impl FnOnce(&mut Group) -> R) -> R {
        let mut g = self.groups.lock().unwrap_or_else(|e| e.into_inner());
        f(g.entry(k.clone()).or_insert_with(Group::new))
    }

    pub fn list(&self, sb: &str) -> Vec<(String, String, &'static str)> {
        let g = self.groups.lock().unwrap_or_else(|e| e.into_inner());
        g.iter()
            .filter(|((s, _), _)| s == sb)
            .map(|((_, id), g)| {
                let state = match g.phase {
                    Phase::Empty => "Empty",
                    Phase::Preparing => "PreparingRebalance",
                    Phase::AwaitingSync => "CompletingRebalance",
                    Phase::Stable => "Stable",
                };
                (id.clone(), g.protocol_type.clone(), state)
            })
            .collect()
    }

    pub async fn join(&self, k: Key, r: JoinRequest) -> Result<Joined, i16> {
        let (id, start) = self.with(&k, |g| {
            let id = if r.member_id.is_empty() {
                format!("mcle-{}", self.ids.fetch_add(1, Ordering::Relaxed))
            } else if g.members.contains_key(&r.member_id) {
                r.member_id.clone()
            } else {
                return Err(UNKNOWN_MEMBER_ID);
            };
            if !g.members.is_empty()
                && g.protocol_type != r.protocol_type
                && g.phase != Phase::Empty
            {
                return Err(INCONSISTENT_GROUP_PROTOCOL);
            }
            g.protocol_type = r.protocol_type.clone();
            g.prepare(r.rebalance_timeout);
            g.members.insert(
                id.clone(),
                Member {
                    protocols: r.protocols.clone(),
                    instance: r.instance.clone(),
                    joined: true,
                    assignment: None,
                },
            );
            if g.leader.is_empty() {
                g.leader = id.clone();
            }
            Ok((id, g.generation))
        })?;
        self.changed.notify_waiters();
        loop {
            let notified = self.changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let (done, deadline) = self.with(&k, |g| {
                if g.generation > start || g.phase != Phase::Preparing {
                    return (Some(self.result(g, &id)), g.deadline);
                }
                if g.members.values().all(|m| m.joined) || Instant::now() >= g.deadline {
                    g.complete();
                    return (Some(self.result(g, &id)), g.deadline);
                }
                (None, g.deadline)
            });
            if let Some(res) = done {
                self.changed.notify_waiters();
                return res;
            }
            let _ = tokio::time::timeout_at(deadline, notified).await;
        }
    }

    fn result(&self, g: &Group, id: &str) -> Result<Joined, i16> {
        if !g.members.contains_key(id) {
            return Err(UNKNOWN_MEMBER_ID);
        }
        let protocol = g.protocol.clone();
        let members = if g.leader == id {
            g.members
                .iter()
                .map(|(mid, m)| {
                    let meta = m
                        .protocols
                        .iter()
                        .find(|(n, _)| Some(n) == protocol.as_ref())
                        .map(|(_, d)| d.clone())
                        .unwrap_or_default();
                    (mid.clone(), m.instance.clone(), meta)
                })
                .collect()
        } else {
            Vec::new()
        };
        Ok(Joined {
            generation: g.generation,
            protocol,
            protocol_type: g.protocol_type.clone(),
            leader: g.leader.clone(),
            member_id: id.to_string(),
            members,
        })
    }

    fn check(g: &Group, member: &str, generation: i32) -> Result<(), i16> {
        if !g.members.contains_key(member) {
            Err(UNKNOWN_MEMBER_ID)
        } else if g.generation != generation {
            Err(ILLEGAL_GENERATION)
        } else if g.phase == Phase::Preparing {
            Err(REBALANCE_IN_PROGRESS)
        } else {
            Ok(())
        }
    }

    pub async fn sync(
        &self,
        k: Key,
        member: &str,
        generation: i32,
        assignments: Vec<(String, Vec<u8>)>,
    ) -> Result<(Option<String>, String, Vec<u8>), i16> {
        let deadline = Instant::now() + Duration::from_secs(30);
        self.with(&k, |g| {
            Self::check(g, member, generation)?;
            if g.leader == member && g.phase == Phase::AwaitingSync {
                for (mid, a) in assignments {
                    if let Some(m) = g.members.get_mut(&mid) {
                        m.assignment = Some(a);
                    }
                }
                g.phase = Phase::Stable;
            }
            Ok::<(), i16>(())
        })?;
        self.changed.notify_waiters();
        loop {
            let notified = self.changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let done = self.with(&k, |g| {
                if let Err(e) = Self::check(g, member, generation) {
                    return Some(Err(e));
                }
                (g.phase == Phase::Stable).then(|| {
                    Ok((
                        g.protocol.clone(),
                        g.protocol_type.clone(),
                        g.members[member].assignment.clone().unwrap_or_default(),
                    ))
                })
            });
            if let Some(r) = done {
                return r;
            }
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                return Err(REBALANCE_IN_PROGRESS);
            }
        }
    }

    pub fn heartbeat(&self, k: Key, member: &str, generation: i32) -> i16 {
        self.with(&k, |g| match Self::check(g, member, generation) {
            Err(REBALANCE_IN_PROGRESS) if !g.members[member].joined => REBALANCE_IN_PROGRESS,
            Err(REBALANCE_IN_PROGRESS) => 0,
            Err(e) => e,
            Ok(()) => 0,
        })
    }

    /// Validates an offset commit from a group member; generation -1 means a simple consumer.
    pub fn commit_allowed(&self, k: Key, member: &str, generation: i32) -> i16 {
        if generation < 0 {
            return 0;
        }
        self.with(&k, |g| match Self::check(g, member, generation) {
            Err(REBALANCE_IN_PROGRESS) => 0,
            Err(e) => e,
            Ok(()) => 0,
        })
    }

    pub fn leave(&self, k: Key, member: &str) -> i16 {
        let code = self.with(&k, |g| {
            if g.members.remove(member).is_none() {
                return UNKNOWN_MEMBER_ID;
            }
            if g.members.is_empty() {
                g.phase = Phase::Empty;
                g.leader.clear();
                g.protocol = None;
            } else {
                if g.leader == member {
                    g.leader.clear();
                }
                g.prepare(Duration::from_secs(30));
            }
            0
        });
        self.changed.notify_waiters();
        code
    }
}
