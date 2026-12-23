//! `StreamingPull`: leases and acknowledgements over one stream, on the same queue operations
//! as `pull`, `acknowledge` and `modifyAckDeadline`.

use crate::messages::{check_deadline, invalid};
use crate::{gen, PubSub};
use mcle_sdk::{CloudError, MessageSink, MessageSource, RequestContext, StreamOp};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::time::Duration;

pub(crate) static STREAMS: [StreamOp; 1] = [StreamOp {
    method: "google.pubsub.v1.Subscriber/StreamingPull",
    op: gen::op::PROJECTS_SUBSCRIPTIONS_STREAMING_PULL,
}];

/// Messages leased per response at most.
const BATCH: usize = 100;
const POLL: Duration = Duration::from_millis(50);

struct Stream {
    subscription: String,
    ack_deadline: u64,
    /// Zero for no limit.
    max_messages: usize,
    max_bytes: usize,
    /// Ack id and size of what this stream delivered and the client may still hold.
    outstanding: HashMap<String, usize>,
    announced: bool,
}

/// proto3 JSON writes `int64` as a string.
fn number(v: &Value) -> u64 {
    v.as_u64().or_else(|| v.as_str()?.parse().ok()).unwrap_or(0)
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect()
}

/// The payload and attribute bytes of a stored (REST form) message.
fn size(message: &Value) -> usize {
    let data = message["data"].as_str().map_or(0, |d| d.len() / 4 * 3);
    let attributes = message["attributes"].as_object().map_or(0, |a| {
        a.iter()
            .map(|(k, v)| k.len() + v.as_str().map_or(0, str::len))
            .sum()
    });
    data + attributes
}

impl PubSub {
    pub(crate) async fn streaming_pull(
        &self,
        ctx: &RequestContext,
        input: &mut dyn MessageSource,
        output: &mut dyn MessageSink,
    ) -> Result<(), CloudError> {
        let Some(first) = input.recv().await else {
            return Ok(());
        };
        let first = first?;
        let mut stream = Stream {
            subscription: first["subscription"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
            ack_deadline: number(&first["streamAckDeadlineSeconds"]),
            max_messages: number(&first["maxOutstandingMessages"]) as usize,
            max_bytes: number(&first["maxOutstandingBytes"]) as usize,
            outstanding: HashMap::new(),
            announced: false,
        };
        let sub = self.subscription(ctx, &stream.subscription)?;
        if !(10..=600).contains(&stream.ack_deadline) {
            return Err(invalid(format!(
                "Invalid stream ack deadline given: {}. It must be between 10 and 600 seconds.",
                stream.ack_deadline
            )));
        }
        if sub.body["enableExactlyOnceDelivery"].as_bool() == Some(true) {
            return Err(CloudError::not_implemented(
                "pubsub",
                "exactly-once delivery",
            ));
        }
        self.apply(ctx, &mut stream, &first)?;
        let mut poll = tokio::time::interval(POLL);
        poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                message = input.recv() => match message {
                    Some(m) => self.apply(ctx, &mut stream, &m?)?,
                    None => return Ok(()),
                },
                _ = poll.tick() => self.deliver(ctx, &mut stream, output).await?,
            }
        }
    }

    /// The acknowledgements and deadline changes a request carries.
    fn apply(
        &self,
        ctx: &RequestContext,
        stream: &mut Stream,
        request: &Value,
    ) -> Result<(), CloudError> {
        let deadline = number(&request["streamAckDeadlineSeconds"]);
        if (10..=600).contains(&deadline) {
            stream.ack_deadline = deadline;
        }
        let acks = strings(&request["ackIds"]);
        let modify = strings(&request["modifyDeadlineAckIds"]);
        if acks.is_empty() && modify.is_empty() {
            return Ok(());
        }
        let sub = self.subscription(ctx, &stream.subscription)?;
        let k = self.queue(ctx, &sub)?;
        self.ack(ctx, &k, &acks);
        let seconds = request["modifyDeadlineSeconds"].as_array();
        for (i, id) in modify.into_iter().enumerate() {
            let secs = seconds.and_then(|s| s.get(i)).map_or(0, number);
            check_deadline(secs)?;
            self.modify_deadline(ctx, &k, &[id], secs);
        }
        Ok(())
    }

    /// Sends what flow control allows. Acknowledgements also arrive as unary calls, so what is
    /// outstanding is read back from the queue.
    async fn deliver(
        &self,
        ctx: &RequestContext,
        stream: &mut Stream,
        output: &mut dyn MessageSink,
    ) -> Result<(), CloudError> {
        let sub = self.subscription(ctx, &stream.subscription)?;
        let k = self.queue(ctx, &sub)?;
        if !stream.outstanding.is_empty() {
            let now = self.host.clock.now();
            let held: std::collections::HashSet<String> = self
                .queues
                .browse(&ctx.sandbox, &k, 0, usize::MAX)
                .unwrap_or_default()
                .into_iter()
                .filter(|m| m.visible_at > now)
                .filter_map(|m| m.receipt)
                .collect();
            stream.outstanding.retain(|id, _| held.contains(id));
        }
        let mut count = BATCH;
        if stream.max_messages > 0 {
            count = count.min(stream.max_messages.saturating_sub(stream.outstanding.len()));
        }
        if count > 0 && stream.max_bytes > 0 {
            let mut used: usize = stream.outstanding.values().sum();
            let waiting = self
                .queues
                .peek(&ctx.sandbox, &k, count)
                .unwrap_or_default();
            count = waiting
                .iter()
                .take_while(|m| {
                    let message = serde_json::from_str(&m.body).unwrap_or_default();
                    // One message larger than the whole limit is still delivered on its own.
                    let fits = used == 0 || used + size(&message) <= stream.max_bytes;
                    used += size(&message);
                    fits
                })
                .count();
        }
        if count == 0 {
            return Ok(());
        }
        let received = self.lease(ctx, &sub, &k, count, Some(stream.ack_deadline))?;
        if received.is_empty() {
            return Ok(());
        }
        for r in &received {
            if let Some(id) = r["ackId"].as_str() {
                stream
                    .outstanding
                    .insert(id.to_string(), size(&r["message"]));
            }
        }
        let mut response = json!({"receivedMessages": received});
        if !stream.announced {
            stream.announced = true;
            response["subscriptionProperties"] = json!({
                "messageOrderingEnabled": sub.body["enableMessageOrdering"].as_bool().unwrap_or(false),
            });
        }
        output.send(response).await
    }
}
