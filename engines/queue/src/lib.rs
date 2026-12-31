#![forbid(unsafe_code)]
//! Message queues shared by every queue facade: delayed and in-flight messages with visibility
//! timeouts, receipts, retention, FIFO message groups with deduplication, and moves to a
//! dead-letter queue after too many receives. Facades keep each queue's wire attributes in
//! `Config::meta` (or their own records) and map these results to their wire shapes.

use mcle_sdk::inspect::{InspectedMessage, MessageState};
use mcle_sdk::{CloudError, Host, SandboxId, Store};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::Mutex;
use time::{Duration, OffsetDateTime};

const NS: &str = "queues";

static WRITE: Mutex<()> = Mutex::new(());

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DeadLetter {
    /// Engine key of the dead-letter queue.
    pub queue: String,
    /// A message received this many times moves there instead of being received again.
    pub max_receives: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Config {
    /// Seconds a received message stays hidden.
    pub visibility: u64,
    /// Seconds a sent message stays hidden before its first receive.
    pub delay: u64,
    /// Seconds a message is kept.
    pub retention: u64,
    /// Messages carry a group and are handed out one group at a time, in order.
    pub fifo: bool,
    /// Seconds a deduplication id is remembered.
    pub dedup_window: u64,
    pub dead_letter: Option<DeadLetter>,
    /// Facade fields kept with the queue.
    #[serde(default)]
    pub meta: Value,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            visibility: 30,
            delay: 0,
            retention: 345_600,
            fifo: false,
            dedup_window: 300,
            dead_letter: None,
            meta: Value::Null,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub id: String,
    pub body: String,
    /// Facade fields: attributes, checksums, system properties.
    #[serde(default)]
    pub meta: Value,
    /// Send order within the queue, from 1.
    pub seq: u64,
    #[serde(with = "time::serde::rfc3339")]
    pub sent: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub visible_at: OffsetDateTime,
    pub receives: u32,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub first_received: Option<OffsetDateTime>,
    /// The receipt of the latest receive, if any.
    pub receipt: Option<String>,
    pub group: Option<String>,
    pub dedup: Option<String>,
    /// The queue a dead-lettered message came from.
    #[serde(default)]
    pub origin: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Dedup {
    #[serde(with = "time::serde::rfc3339")]
    expires: OffsetDateTime,
    id: String,
    seq: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Queue {
    config: Config,
    messages: Vec<Message>,
    #[serde(default)]
    dedup: BTreeMap<String, Dedup>,
    seq: u64,
}

#[derive(Clone, Debug, Default)]
pub struct NewMessage {
    pub body: String,
    pub meta: Value,
    /// Overrides the queue's delay.
    pub delay: Option<u64>,
    pub group: Option<String>,
    pub dedup: Option<String>,
    /// A caller-chosen message id.
    pub id: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Sent {
    pub id: String,
    pub seq: u64,
    /// The deduplication id was seen within the window; nothing was enqueued.
    pub duplicate: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub visible: usize,
    pub in_flight: usize,
    pub delayed: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub enum QueueError {
    NoSuchQueue,
    /// No in-flight message has this receipt.
    NotInFlight,
    Store(String),
}

impl From<CloudError> for QueueError {
    fn from(e: CloudError) -> Self {
        QueueError::Store(e.message)
    }
}

pub struct QueueEngine {
    queues: Store<Queue>,
    host: Host,
}

impl QueueEngine {
    pub fn new(host: &Host) -> Self {
        QueueEngine {
            queues: Store::new(host.state.clone(), NS),
            host: host.clone(),
        }
    }

    fn now(&self) -> OffsetDateTime {
        self.host.clock.now()
    }

    fn load(&self, sb: &SandboxId, key: &str) -> Result<Queue, QueueError> {
        self.queues.get(sb, key).ok_or(QueueError::NoSuchQueue)
    }

    /// Creates the queue, or returns false and leaves an existing one alone.
    pub fn create(&self, sb: &SandboxId, key: &str, config: Config) -> Result<bool, QueueError> {
        let q = Queue {
            config,
            messages: Vec::new(),
            dedup: BTreeMap::new(),
            seq: 0,
        };
        Ok(self.queues.insert_new(sb, key, &q)?)
    }

    pub fn exists(&self, sb: &SandboxId, key: &str) -> bool {
        self.queues.get(sb, key).is_some()
    }

    pub fn config(&self, sb: &SandboxId, key: &str) -> Option<Config> {
        self.queues.get(sb, key).map(|q| q.config)
    }

    pub fn configure(
        &self,
        sb: &SandboxId,
        key: &str,
        f: impl FnOnce(&mut Config),
    ) -> Result<Config, QueueError> {
        let _g = WRITE.lock();
        let mut q = self.load(sb, key)?;
        f(&mut q.config);
        self.queues.put(sb, key, &q)?;
        Ok(q.config)
    }

    /// Removes the queue and its messages.
    pub fn remove(&self, sb: &SandboxId, key: &str) -> bool {
        // A send in progress would write the queue back.
        let _g = WRITE.lock();
        self.queues.delete(sb, key).is_some()
    }

    /// Queue keys starting with `prefix`, with their configuration.
    pub fn list(&self, sb: &SandboxId, prefix: &str) -> Vec<(String, Config)> {
        let mut all: Vec<_> = self
            .queues
            .list(sb, prefix)
            .into_iter()
            .map(|(k, q)| (k, q.config))
            .collect();
        all.sort_by(|a, b| a.0.cmp(&b.0));
        all
    }

    fn expire(q: &mut Queue, now: OffsetDateTime) {
        let keep = Duration::seconds(q.config.retention as i64);
        q.messages.retain(|m| m.sent + keep > now);
        q.dedup.retain(|_, d| d.expires > now);
    }

    pub fn send(&self, sb: &SandboxId, key: &str, m: NewMessage) -> Result<Sent, QueueError> {
        let _g = WRITE.lock();
        let mut q = self.load(sb, key)?;
        let now = self.now();
        Self::expire(&mut q, now);
        if let Some(d) = m.dedup.as_ref().and_then(|d| q.dedup.get(d)) {
            return Ok(Sent {
                id: d.id.clone(),
                seq: d.seq,
                duplicate: true,
            });
        }
        q.seq += 1;
        let id = m.id.unwrap_or_else(|| self.host.ids.uuid().to_string());
        let delay = m.delay.unwrap_or(q.config.delay);
        if let Some(d) = &m.dedup {
            q.dedup.insert(
                d.clone(),
                Dedup {
                    expires: now + Duration::seconds(q.config.dedup_window as i64),
                    id: id.clone(),
                    seq: q.seq,
                },
            );
        }
        q.messages.push(Message {
            id: id.clone(),
            body: m.body,
            meta: m.meta,
            seq: q.seq,
            sent: now,
            visible_at: now + Duration::seconds(delay as i64),
            receives: 0,
            first_received: None,
            receipt: None,
            group: m.group,
            dedup: m.dedup,
            origin: None,
        });
        let seq = q.seq;
        self.queues.put(sb, key, &q)?;
        Ok(Sent {
            id,
            seq,
            duplicate: false,
        })
    }

    /// Moves visible messages that reached the dead-letter receive count. The dead-letter
    /// queue keeps their ids and receive counts; a missing one drops them.
    fn dead_letter(&self, sb: &SandboxId, key: &str, q: &mut Queue, now: OffsetDateTime) {
        let Some(dl) = q.config.dead_letter.clone() else {
            return;
        };
        let (moved, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut q.messages)
            .into_iter()
            .partition(|m| m.visible_at <= now && m.receives >= dl.max_receives);
        q.messages = kept;
        if moved.is_empty() {
            return;
        }
        let Some(mut target) = self.queues.get(sb, &dl.queue) else {
            return;
        };
        for mut m in moved {
            target.seq += 1;
            m.seq = target.seq;
            m.receipt = None;
            m.visible_at = now;
            m.origin = Some(key.to_string());
            target.messages.push(m);
        }
        let _ = self.queues.put(sb, &dl.queue, &target);
    }

    /// Hands out up to `max` visible messages, hiding each for `visibility` seconds (the
    /// queue's default when `None`). A FIFO queue skips groups with a message in flight;
    /// messages without a group are not ordered.
    pub fn receive(
        &self,
        sb: &SandboxId,
        key: &str,
        max: usize,
        visibility: Option<u64>,
    ) -> Result<Vec<Message>, QueueError> {
        let _g = WRITE.lock();
        let mut q = self.load(sb, key)?;
        let now = self.now();
        Self::expire(&mut q, now);
        self.dead_letter(sb, key, &mut q, now);
        let hide = Duration::seconds(visibility.unwrap_or(q.config.visibility) as i64);
        let busy: Vec<Option<String>> = if q.config.fifo {
            q.messages
                .iter()
                .filter(|m| m.visible_at > now && m.receipt.is_some())
                .map(|m| m.group.clone())
                .collect()
        } else {
            Vec::new()
        };
        q.messages.sort_by_key(|m| m.seq);
        let mut blocked = busy;
        let mut out = Vec::new();
        for m in q.messages.iter_mut() {
            if out.len() == max {
                break;
            }
            if q.config.fifo && m.group.is_some() && blocked.contains(&m.group) {
                continue;
            }
            if m.visible_at > now {
                if q.config.fifo && m.group.is_some() {
                    // A delayed message holds back the rest of its group.
                    blocked.push(m.group.clone());
                }
                continue;
            }
            m.receives += 1;
            m.first_received.get_or_insert(now);
            m.receipt = Some(format!("{}:{}", m.id, self.host.ids.alnum(40)));
            m.visible_at = now + hide;
            out.push(m.clone());
        }
        self.queues.put(sb, key, &q)?;
        Ok(out)
    }

    /// Visible messages in order, without receiving them.
    pub fn peek(&self, sb: &SandboxId, key: &str, max: usize) -> Result<Vec<Message>, QueueError> {
        let mut q = self.load(sb, key)?;
        let now = self.now();
        Self::expire(&mut q, now);
        q.messages.sort_by_key(|m| m.seq);
        Ok(q.messages
            .into_iter()
            .filter(|m| m.visible_at <= now)
            .take(max)
            .collect())
    }

    /// Every message from sequence number `from`, in order, whatever its state.
    pub fn browse(
        &self,
        sb: &SandboxId,
        key: &str,
        from: u64,
        max: usize,
    ) -> Result<Vec<Message>, QueueError> {
        let mut q = self.load(sb, key)?;
        Self::expire(&mut q, self.now());
        q.messages.sort_by_key(|m| m.seq);
        Ok(q.messages
            .into_iter()
            .filter(|m| m.seq >= from)
            .take(max)
            .collect())
    }

    /// The newest `limit` messages in send order, whatever their state, for inspection.
    /// Nothing is received, moved or written; the body is the stored string.
    pub fn inspect(&self, sb: &SandboxId, key: &str, limit: usize) -> Vec<InspectedMessage> {
        let mut all = self.browse(sb, key, 0, usize::MAX).unwrap_or_default();
        let now = self.now();
        all.drain(..all.len().saturating_sub(limit));
        all.into_iter()
            .map(|m| {
                let mut out = InspectedMessage::new(m.id, m.body);
                out.time = Some(m.sent);
                out.receives = Some(m.receives);
                out.state = Some(if m.visible_at <= now {
                    MessageState::Visible
                } else if m.receipt.is_some() {
                    MessageState::InFlight
                } else {
                    MessageState::Delayed
                });
                out
            })
            .collect()
    }

    /// Deletes the message last received with `receipt`. Returns false when no message holds
    /// it (already deleted, or received again since).
    pub fn delete(&self, sb: &SandboxId, key: &str, receipt: &str) -> Result<bool, QueueError> {
        let _g = WRITE.lock();
        let mut q = self.load(sb, key)?;
        let before = q.messages.len();
        q.messages.retain(|m| m.receipt.as_deref() != Some(receipt));
        let gone = q.messages.len() != before;
        if gone {
            self.queues.put(sb, key, &q)?;
        }
        Ok(gone)
    }

    /// Deletes a message by id, whatever its state.
    pub fn delete_id(&self, sb: &SandboxId, key: &str, id: &str) -> Result<bool, QueueError> {
        let _g = WRITE.lock();
        let mut q = self.load(sb, key)?;
        let before = q.messages.len();
        q.messages.retain(|m| m.id != id);
        let gone = q.messages.len() != before;
        if gone {
            self.queues.put(sb, key, &q)?;
        }
        Ok(gone)
    }

    /// Hides the in-flight message with `receipt` for `seconds` from now; 0 makes it visible.
    pub fn change_visibility(
        &self,
        sb: &SandboxId,
        key: &str,
        receipt: &str,
        seconds: u64,
    ) -> Result<Message, QueueError> {
        let _g = WRITE.lock();
        let mut q = self.load(sb, key)?;
        let now = self.now();
        let m = q
            .messages
            .iter_mut()
            .find(|m| m.receipt.as_deref() == Some(receipt) && m.visible_at > now)
            .ok_or(QueueError::NotInFlight)?;
        m.visible_at = now + Duration::seconds(seconds as i64);
        let out = m.clone();
        self.queues.put(sb, key, &q)?;
        Ok(out)
    }

    /// Changes a message's body or facade fields in place (Azure Update Message).
    pub fn update(
        &self,
        sb: &SandboxId,
        key: &str,
        receipt: &str,
        f: impl FnOnce(&mut Message),
    ) -> Result<Message, QueueError> {
        let _g = WRITE.lock();
        let mut q = self.load(sb, key)?;
        let m = q
            .messages
            .iter_mut()
            .find(|m| m.receipt.as_deref() == Some(receipt))
            .ok_or(QueueError::NotInFlight)?;
        f(m);
        let out = m.clone();
        self.queues.put(sb, key, &q)?;
        Ok(out)
    }

    pub fn purge(&self, sb: &SandboxId, key: &str) -> Result<usize, QueueError> {
        let _g = WRITE.lock();
        let mut q = self.load(sb, key)?;
        let n = q.messages.len();
        q.messages.clear();
        self.queues.put(sb, key, &q)?;
        Ok(n)
    }

    pub fn stats(&self, sb: &SandboxId, key: &str) -> Result<Stats, QueueError> {
        let mut q = self.load(sb, key)?;
        let now = self.now();
        Self::expire(&mut q, now);
        let mut s = Stats::default();
        for m in &q.messages {
            if m.visible_at <= now {
                s.visible += 1;
            } else if m.receipt.is_some() {
                s.in_flight += 1;
            } else {
                s.delayed += 1;
            }
        }
        Ok(s)
    }

    /// Moves up to `max` messages (all when `None`) from `from`, oldest first, to the end of
    /// `to`, or of the queue each was dead-lettered from when `to` is `None`. Moved messages
    /// are visible at once with their receive counts reset. Returns how many moved.
    pub fn redrive(
        &self,
        sb: &SandboxId,
        from: &str,
        to: Option<&str>,
        max: Option<usize>,
    ) -> Result<usize, QueueError> {
        let _g = WRITE.lock();
        let mut src = self.load(sb, from)?;
        if let Some(t) = to {
            self.load(sb, t)?;
        }
        let now = self.now();
        src.messages.sort_by_key(|m| m.seq);
        let n = max.unwrap_or(usize::MAX).min(src.messages.len());
        let mut targets: BTreeMap<String, Queue> = BTreeMap::new();
        let mut kept = Vec::new();
        let mut moved = 0;
        for mut m in src.messages.drain(..) {
            let dest = to.map(str::to_string).or_else(|| m.origin.clone());
            let dest = match dest {
                Some(d) if moved < n && d != from => d,
                _ => {
                    kept.push(m);
                    continue;
                }
            };
            if !targets.contains_key(&dest) {
                match self.queues.get(sb, &dest) {
                    Some(q) => {
                        targets.insert(dest.clone(), q);
                    }
                    None => {
                        kept.push(m);
                        continue;
                    }
                }
            }
            let Some(t) = targets.get_mut(&dest) else {
                continue;
            };
            t.seq += 1;
            m.seq = t.seq;
            m.receipt = None;
            m.receives = 0;
            m.first_received = None;
            m.origin = None;
            m.visible_at = now;
            t.messages.push(m);
            moved += 1;
        }
        src.messages = kept;
        self.queues.put(sb, from, &src)?;
        for (k, q) in targets {
            self.queues.put(sb, &k, &q)?;
        }
        Ok(moved)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    const Q: &str = "acct/q";

    fn engine() -> (QueueEngine, Host) {
        let host = mcle_core::build_host(&mcle_core::CoreOptions {
            clock: "fixed:2026-01-01T00:00:00Z".into(),
            ..Default::default()
        })
        .unwrap();
        (QueueEngine::new(&host), host)
    }

    fn sb() -> SandboxId {
        SandboxId::default()
    }

    fn msg(body: &str) -> NewMessage {
        NewMessage {
            body: body.into(),
            ..Default::default()
        }
    }

    #[test]
    fn received_messages_hide_until_their_visibility_ends() {
        let (e, host) = engine();
        e.create(&sb(), Q, Config::default()).unwrap();
        e.send(&sb(), Q, msg("a")).unwrap();
        e.send(&sb(), Q, msg("b")).unwrap();
        let got = e.receive(&sb(), Q, 1, Some(10)).unwrap();
        assert_eq!(got[0].body, "a");
        assert_eq!(got[0].receives, 1);
        assert_eq!(
            e.stats(&sb(), Q).unwrap(),
            Stats {
                visible: 1,
                in_flight: 1,
                delayed: 0
            }
        );
        assert_eq!(e.receive(&sb(), Q, 10, None).unwrap()[0].body, "b");
        assert!(e.receive(&sb(), Q, 10, None).unwrap().is_empty());
        host.clock.advance(Duration::seconds(11));
        let again = e.receive(&sb(), Q, 10, None).unwrap();
        assert_eq!(again.len(), 1);
        assert_eq!(again[0].receives, 2);
        assert!(!e
            .delete(&sb(), Q, got[0].receipt.as_ref().unwrap())
            .unwrap());
        assert!(e
            .delete(&sb(), Q, again[0].receipt.as_ref().unwrap())
            .unwrap());
    }

    #[test]
    fn delays_visibility_changes_and_retention() {
        let (e, host) = engine();
        let cfg = Config {
            delay: 5,
            retention: 60,
            ..Default::default()
        };
        e.create(&sb(), Q, cfg).unwrap();
        e.send(&sb(), Q, msg("late")).unwrap();
        e.send(
            &sb(),
            Q,
            NewMessage {
                delay: Some(0),
                ..msg("now")
            },
        )
        .unwrap();
        assert_eq!(e.stats(&sb(), Q).unwrap().delayed, 1);
        let got = e.receive(&sb(), Q, 10, None).unwrap();
        assert_eq!(got.len(), 1);
        let r = got[0].receipt.clone().unwrap();
        e.change_visibility(&sb(), Q, &r, 0).unwrap();
        assert_eq!(
            e.change_visibility(&sb(), Q, &r, 5),
            Err(QueueError::NotInFlight)
        );
        host.clock.advance(Duration::seconds(5));
        assert_eq!(e.peek(&sb(), Q, 10).unwrap().len(), 2);
        host.clock.advance(Duration::seconds(60));
        assert_eq!(e.stats(&sb(), Q).unwrap(), Stats::default());
    }

    #[test]
    fn fifo_groups_go_one_at_a_time_and_dedup_within_the_window() {
        let (e, host) = engine();
        let cfg = Config {
            fifo: true,
            ..Default::default()
        };
        e.create(&sb(), Q, cfg).unwrap();
        let send = |body: &str, group: &str, dedup: &str| {
            e.send(
                &sb(),
                Q,
                NewMessage {
                    group: Some(group.into()),
                    dedup: Some(dedup.into()),
                    ..msg(body)
                },
            )
            .unwrap()
        };
        let first = send("a1", "a", "1");
        send("a2", "a", "2");
        send("b1", "b", "3");
        let dup = send("a1 again", "a", "1");
        assert!(dup.duplicate);
        assert_eq!(dup.id, first.id);
        let got = e.receive(&sb(), Q, 1, None).unwrap();
        assert_eq!(got[0].body, "a1");
        let next = e.receive(&sb(), Q, 10, None).unwrap();
        assert_eq!(
            next.iter().map(|m| m.body.as_str()).collect::<Vec<_>>(),
            ["b1"]
        );
        e.delete(&sb(), Q, got[0].receipt.as_ref().unwrap())
            .unwrap();
        assert_eq!(e.receive(&sb(), Q, 10, None).unwrap()[0].body, "a2");
        host.clock.advance(Duration::seconds(301));
        assert!(!send("a1 later", "a", "1").duplicate);
    }

    #[test]
    fn messages_move_to_the_dead_letter_queue_after_max_receives() {
        let (e, host) = engine();
        e.create(&sb(), "acct/dlq", Config::default()).unwrap();
        let cfg = Config {
            visibility: 1,
            dead_letter: Some(DeadLetter {
                queue: "acct/dlq".into(),
                max_receives: 2,
            }),
            ..Default::default()
        };
        e.create(&sb(), Q, cfg).unwrap();
        e.send(&sb(), Q, msg("poison")).unwrap();
        for _ in 0..2 {
            assert_eq!(e.receive(&sb(), Q, 1, None).unwrap().len(), 1);
            host.clock.advance(Duration::seconds(2));
        }
        assert!(e.receive(&sb(), Q, 1, None).unwrap().is_empty());
        let dead = e.receive(&sb(), "acct/dlq", 1, None).unwrap();
        assert_eq!(dead[0].body, "poison");
        assert_eq!(dead[0].receives, 3);
        host.clock.advance(Duration::seconds(31));
        assert_eq!(e.redrive(&sb(), "acct/dlq", None, None).unwrap(), 1);
        assert_eq!(e.receive(&sb(), Q, 1, None).unwrap()[0].receives, 1);
    }

    #[test]
    fn inspection_changes_nothing() {
        let (e, host) = engine();
        let cfg = Config {
            dead_letter: Some(DeadLetter {
                queue: "acct/dlq".into(),
                max_receives: 1,
            }),
            visibility: 5,
            ..Default::default()
        };
        e.create(&sb(), Q, cfg).unwrap();
        for body in ["a", "b", "c"] {
            e.send(&sb(), Q, msg(body)).unwrap();
        }
        e.receive(&sb(), Q, 1, None).unwrap();
        let before = host.state.export();
        let seen = e.inspect(&sb(), Q, 2);
        assert_eq!(seen[0].body, b"b");
        assert_eq!(seen[1].body, b"c");
        let first = e.inspect(&sb(), Q, 10).remove(0);
        assert_eq!(first.state, Some(MessageState::InFlight));
        assert_eq!(first.receives, Some(1));
        host.clock.advance(Duration::seconds(6));
        // Due for the dead-letter queue, but only a receive moves it.
        assert_eq!(e.inspect(&sb(), Q, 10).len(), 3);
        assert!(e.inspect(&sb(), "acct/dlq", 10).is_empty());
        assert_eq!(host.state.export(), before);
        assert!(e.inspect(&SandboxId("other".into()), Q, 10).is_empty());
    }

    #[test]
    fn missing_queues_are_reported() {
        let (e, _) = engine();
        assert_eq!(e.send(&sb(), Q, msg("x")), Err(QueueError::NoSuchQueue));
        assert!(e.create(&sb(), Q, Config::default()).unwrap());
        assert!(!e.create(&sb(), Q, Config::default()).unwrap());
        assert_eq!(e.purge(&sb(), Q).unwrap(), 0);
        assert!(e.remove(&sb(), Q));
        assert!(!e.exists(&sb(), Q));
    }
}
