use crate::{Streaming, KINDS};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use mcle_engine_log::{Config, LogError, NewRecord, Partition};
use mcle_sdk::{CloudError, OpInput, OpOutput, RequestContext};
use serde_json::{json, Value};
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

const MAX_MESSAGE: usize = 1024 * 1024;

fn invalid(msg: impl Into<String>) -> CloudError {
    CloudError::invalid(msg.into()).with_code("InvalidParameter")
}

fn rfc3339(t: OffsetDateTime) -> String {
    t.format(&Rfc3339).unwrap_or_default()
}

fn parse_time(v: &Value) -> Result<OffsetDateTime, CloudError> {
    v.as_str()
        .and_then(|s| OffsetDateTime::parse(s, &Rfc3339).ok())
        .ok_or_else(|| invalid("time must be an RFC 3339 timestamp"))
}

fn fnv(b: &[u8]) -> u64 {
    b.iter().fold(0xcbf2_9ce4_8422_2325, |h, x| {
        (h ^ u64::from(*x)).wrapping_mul(0x0100_0000_01b3)
    })
}

fn cursor(v: &Value) -> String {
    B64.encode(v.to_string())
}

fn uncursor(s: &str) -> Result<Value, CloudError> {
    B64.decode(s)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .ok_or_else(|| invalid("The cursor is invalid"))
}

fn partition_arg(v: &Value) -> Result<u32, CloudError> {
    v.as_str()
        .and_then(|s| s.parse().ok())
        .or_else(|| v.as_u64().map(|n| n as u32))
        .ok_or_else(|| invalid("partition is required"))
}

fn log_err(e: LogError) -> CloudError {
    match e {
        LogError::NoSuchLog => {
            CloudError::not_found("The stream was not found").with_code("NotAuthorizedOrNotFound")
        }
        LogError::NoSuchPartition => invalid("The partition does not exist"),
        LogError::OffsetOutOfRange { start, next } => {
            invalid(format!("The offset is outside the range {start} to {next}"))
        }
        LogError::Closed => invalid("The partition is closed"),
        LogError::Store(m) => CloudError::internal(m),
    }
}

impl Streaming {
    /// The stream's log, created with the stream's partitions and retention on first use.
    fn log(
        &self,
        ctx: &RequestContext,
        id: &str,
    ) -> Result<(String, Value, Vec<Partition>), CloudError> {
        let stream = self.ocids.get(ctx, &KINDS[0], id)?;
        let key = format!("ocistream/{id}");
        let n = stream["partitions"].as_u64().unwrap_or(1).max(1) as usize;
        let hours = stream["retentionInHours"].as_u64().unwrap_or(24);
        self.logs
            .create(
                &ctx.sandbox,
                &key,
                vec![Value::Null; n],
                Config {
                    retention: Some(hours * 3600),
                    meta: json!({"groups": {}}),
                },
            )
            .map_err(log_err)?;
        let parts = self.logs.partitions(&ctx.sandbox, &key).map_err(log_err)?;
        Ok((key, stream, parts))
    }

    pub(crate) fn remove_log(&self, ctx: &RequestContext, id: &str) {
        self.logs.remove(&ctx.sandbox, &format!("ocistream/{id}"));
    }

    pub(crate) fn messages(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let id = input.param("streamId").unwrap_or_default().to_string();
        let (key, _, parts) = self.log(ctx, &id)?;
        let sb = &ctx.sandbox;
        let b = &input.body;
        match op {
            "PutMessages" => {
                let msgs = b["messages"].as_array().cloned().unwrap_or_default();
                if msgs.is_empty() {
                    return Err(invalid("messages must not be empty"));
                }
                let mut rr = parts.iter().map(|p| p.next).sum::<u64>();
                let mut entries = Vec::new();
                for m in msgs {
                    let decode = |v: &Value| -> Result<Option<Vec<u8>>, CloudError> {
                        match v.as_str() {
                            None => Ok(None),
                            Some(s) => B64
                                .decode(s)
                                .map(Some)
                                .map_err(|_| invalid("key and value must be base64")),
                        }
                    };
                    let k = decode(&m["key"])?;
                    let value = decode(&m["value"])?.unwrap_or_default();
                    if value.len() + k.as_ref().map_or(0, Vec::len) > MAX_MESSAGE {
                        entries.push(json!({"error": "MessageTooLarge", "errorMessage": "The message exceeds 1 MB"}));
                        continue;
                    }
                    let p = match &k {
                        Some(k) => (fnv(k) % parts.len() as u64) as u32,
                        None => {
                            rr += 1;
                            (rr % parts.len() as u64) as u32
                        }
                    };
                    let (offsets, at) = self
                        .logs
                        .append(
                            sb,
                            &key,
                            p,
                            vec![NewRecord {
                                key: k,
                                value,
                                ..Default::default()
                            }],
                        )
                        .map_err(log_err)?;
                    entries.push(json!({"partition": p.to_string(), "offset": offsets[0], "timestamp": rfc3339(at)}));
                }
                let failures = entries.iter().filter(|e| e.get("error").is_some()).count();
                Ok(OpOutput::json(
                    json!({"failures": failures, "entries": entries}),
                ))
            }
            "CreateCursor" => {
                let p = partition_arg(&b["partition"])?;
                let part = parts
                    .get(p as usize)
                    .ok_or_else(|| invalid("The partition does not exist"))?;
                let offset = self.start_offset(sb, &key, p, part, b)?;
                Ok(OpOutput::json(
                    json!({"value": cursor(&json!({"s": id, "p": p, "o": offset}))}),
                ))
            }
            "CreateGroupCursor" => {
                let group = b["groupName"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| invalid("groupName is required"))?;
                let committed = self.logs.committed(sb, &key, group).map_err(log_err)?;
                if committed.is_empty() {
                    for (i, part) in parts.iter().enumerate() {
                        let o = self.start_offset(sb, &key, i as u32, part, b)?;
                        self.logs
                            .commit(sb, &key, group, i as u32, o, Value::Null)
                            .map_err(log_err)?;
                    }
                }
                let c = json!({"s": id, "g": group, "i": b["instanceName"], "c": b["commitOnGet"].as_bool().unwrap_or(true)});
                Ok(OpOutput::json(json!({"value": cursor(&c)})))
            }
            "GetMessages" => {
                let c = uncursor(input.query("cursor").unwrap_or_default())?;
                if c["s"] != id.as_str() {
                    return Err(invalid("The cursor belongs to another stream"));
                }
                let limit = input
                    .query("limit")
                    .and_then(|l| l.parse().ok())
                    .unwrap_or(10_000usize)
                    .clamp(1, 10_000);
                let (records, next) = match c["g"].as_str() {
                    None => {
                        let p = c["p"].as_u64().unwrap_or(0) as u32;
                        let part = parts
                            .get(p as usize)
                            .ok_or_else(|| invalid("The cursor is invalid"))?;
                        let from = c["o"].as_u64().unwrap_or(0).clamp(part.start, part.next);
                        let batch = self.logs.read(sb, &key, p, from, limit).map_err(log_err)?;
                        let next = json!({"s": id, "p": p, "o": batch.next});
                        (batch.records, next)
                    }
                    Some(group) => {
                        let committed = self.logs.committed(sb, &key, group).map_err(log_err)?;
                        let mut pos: Vec<u64> = (0..parts.len())
                            .map(|i| {
                                c["pos"][i.to_string()]
                                    .as_u64()
                                    .or_else(|| committed.get(&(i as u32)).map(|x| x.0))
                                    .unwrap_or(0)
                            })
                            .collect();
                        let mut out = Vec::new();
                        for (i, part) in parts.iter().enumerate() {
                            if out.len() >= limit {
                                break;
                            }
                            let from = pos[i].clamp(part.start, part.next);
                            let batch = self
                                .logs
                                .read(sb, &key, i as u32, from, limit - out.len())
                                .map_err(log_err)?;
                            pos[i] = batch.next;
                            out.extend(batch.records);
                        }
                        let mut next = c.clone();
                        if c["c"] == true {
                            for (i, o) in pos.iter().enumerate() {
                                self.logs
                                    .commit(sb, &key, group, i as u32, *o, c["i"].clone())
                                    .map_err(log_err)?;
                            }
                            if let Some(m) = next.as_object_mut() {
                                m.remove("pos");
                            }
                        } else {
                            next["pos"] = pos
                                .iter()
                                .enumerate()
                                .map(|(i, o)| (i.to_string(), json!(o)))
                                .collect::<serde_json::Map<_, _>>()
                                .into();
                        }
                        (out, next)
                    }
                };
                let body: Vec<Value> = records
                    .iter()
                    .map(|r| {
                        json!({"stream": id, "partition": r.partition.to_string(),
                               "key": r.key.as_ref().map(|k| B64.encode(k)), "value": B64.encode(&r.value),
                               "offset": r.offset, "timestamp": rfc3339(r.time)})
                    })
                    .collect();
                Ok(OpOutput::json(json!(body)).with_header("opc-next-cursor", cursor(&next)))
            }
            "ConsumerCommit" | "ConsumerHeartbeat" => {
                let c = uncursor(input.query("cursor").unwrap_or_default())?;
                let group = c["g"]
                    .as_str()
                    .ok_or_else(|| invalid("A group cursor is required"))?;
                let mut next = c.clone();
                if op == "ConsumerCommit" {
                    if let Some(pos) = c["pos"].as_object() {
                        for (p, o) in pos {
                            let p: u32 = p.parse().unwrap_or(0);
                            self.logs
                                .commit(sb, &key, group, p, o.as_u64().unwrap_or(0), Value::Null)
                                .map_err(log_err)?;
                        }
                    }
                    if let Some(m) = next.as_object_mut() {
                        m.remove("pos");
                    }
                }
                Ok(OpOutput::json(json!({"value": cursor(&next)})))
            }
            "GetGroup" => {
                let group = input.param("groupName").unwrap_or_default();
                let committed = self.logs.committed(sb, &key, group).map_err(log_err)?;
                if committed.is_empty() {
                    return Err(CloudError::not_found("The group was not found")
                        .with_code("NotAuthorizedOrNotFound"));
                }
                let reservations: Vec<Value> = committed
                    .iter()
                    .map(|(p, (o, inst))| {
                        let mut r = json!({"partition": p.to_string(), "committedOffset": o});
                        if inst.is_string() {
                            r["reservedInstance"] = inst.clone();
                        }
                        r
                    })
                    .collect();
                Ok(OpOutput::json(
                    json!({"streamId": id, "groupName": group, "reservations": reservations}),
                ))
            }
            "UpdateGroup" => {
                let group = input.param("groupName").unwrap_or_default().to_string();
                for (i, part) in parts.iter().enumerate() {
                    let o = self.start_offset(sb, &key, i as u32, part, b)?;
                    self.logs
                        .commit(sb, &key, &group, i as u32, o, Value::Null)
                        .map_err(log_err)?;
                }
                Ok(OpOutput::empty(200))
            }
            _ => Err(CloudError::not_implemented("streaming", op)),
        }
    }

    fn start_offset(
        &self,
        sb: &mcle_sdk::SandboxId,
        key: &str,
        p: u32,
        part: &Partition,
        b: &Value,
    ) -> Result<u64, CloudError> {
        let offset = || {
            b["offset"]
                .as_u64()
                .ok_or_else(|| invalid("offset is required"))
        };
        Ok(match b["type"].as_str().unwrap_or("TRIM_HORIZON") {
            "TRIM_HORIZON" => part.start,
            "LATEST" => part.next,
            "AT_OFFSET" => offset()?,
            "AFTER_OFFSET" => offset()? + 1,
            "AT_TIME" => self
                .logs
                .offset_at(sb, key, p, parse_time(&b["time"])?)
                .map_err(log_err)?,
            t => return Err(invalid(format!("Unknown cursor type {t}"))),
        }
        .clamp(part.start, part.next))
    }
}
