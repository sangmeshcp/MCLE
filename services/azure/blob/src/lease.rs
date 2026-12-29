//! Leases on containers and blobs, and the checks other operations make against them.

use crate::{error, header, VERSION};
use mcle_engine_crud::CrudEngine;
use mcle_sdk::crud::CrudTarget;
use mcle_sdk::{CloudError, OpInput, OpOutput, SandboxId};
use serde_json::{json, Value};
use time::OffsetDateTime;

const LEASE: &str = "blob_lease";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum State {
    Available,
    Leased,
    Breaking,
    Broken,
    Expired,
}

impl State {
    pub fn name(self) -> &'static str {
        match self {
            State::Available => "available",
            State::Leased => "leased",
            State::Breaking => "breaking",
            State::Broken => "broken",
            State::Expired => "expired",
        }
    }
    /// Whether writes and deletes need the lease id.
    pub fn locked(self) -> bool {
        matches!(self, State::Leased | State::Breaking)
    }
}

pub(crate) struct Lease {
    pub state: State,
    pub id: String,
    /// Seconds; -1 is infinite.
    pub duration: i64,
    started: f64,
    breaking_until: Option<f64>,
}

fn unix(t: OffsetDateTime) -> f64 {
    t.unix_timestamp_nanos() as f64 / 1e9
}

pub(crate) fn key(bucket: &str, blob: Option<&str>) -> String {
    match blob {
        Some(b) => format!("lease:{bucket}\u{1}{b}"),
        None => format!("lease:{bucket}"),
    }
}

pub(crate) fn read(crud: &CrudEngine, sb: &SandboxId, key: &str, now: OffsetDateTime) -> Lease {
    let Some(r) = crud.get(sb, LEASE, key) else {
        return Lease {
            state: State::Available,
            id: String::new(),
            duration: 0,
            started: 0.0,
            breaking_until: None,
        };
    };
    let b = &r.body;
    let duration = b["duration"].as_i64().unwrap_or(-1);
    let started = b["started"].as_f64().unwrap_or_default();
    let breaking_until = b["breaking_until"].as_f64();
    let now = unix(now);
    let state = match breaking_until {
        Some(u) if now < u => State::Breaking,
        Some(_) => State::Broken,
        None if duration > 0 && now >= started + duration as f64 => State::Expired,
        None => State::Leased,
    };
    Lease {
        state,
        id: b["id"].as_str().unwrap_or_default().into(),
        duration,
        started,
        breaking_until,
    }
}

pub(crate) fn remove(crud: &CrudEngine, sb: &SandboxId, key: &str) {
    crud.delete(sb, LEASE, key);
}

fn save(crud: &CrudEngine, sb: &SandboxId, key: &str, body: Value) -> Result<(), CloudError> {
    match crud.get(sb, LEASE, key) {
        Some(r) => {
            crud.replace(sb, r, body)?;
        }
        None => {
            let t = CrudTarget {
                id: key.to_string(),
                name: key.to_string(),
                parent: "/".into(),
            };
            crud.create(sb, LEASE, &t, body)?;
        }
    }
    Ok(())
}

/// The refusal for a request against a leased resource, if any. `required` is set for writes and
/// deletes; a lease id is checked whenever one is sent.
pub(crate) fn guard(
    lease: &Lease,
    input: &OpInput,
    required: bool,
    kind: &str,
) -> Option<OpOutput> {
    let method = input.method.as_str();
    match header(input, "x-ms-lease-id") {
        Some(id) if lease.state.locked() => (!id.eq_ignore_ascii_case(&lease.id)).then(|| {
            error(
                method,
                412,
                &format!("LeaseIdMismatchWith{kind}Operation"),
                "The lease ID specified did not match the lease ID for the resource.",
            )
        }),
        Some(_) => Some(error(
            method,
            412,
            &format!("LeaseNotPresentWith{kind}Operation"),
            "There is currently no lease on the resource.",
        )),
        None if required && lease.state.locked() => Some(error(
            method,
            412,
            "LeaseIdMissing",
            "There is currently a lease on the resource and no lease ID was specified in the request.",
        )),
        None => None,
    }
}

fn is_guid(s: &str) -> bool {
    let s = s.trim_matches(|c| c == '{' || c == '}');
    let hex = s.chars().filter(|c| c.is_ascii_hexdigit()).count();
    hex == 32 && s.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
}

/// Acquire, renew, change, release or break, from the operation name's verb.
pub(crate) fn operate(
    crud: &CrudEngine,
    sb: &SandboxId,
    key: &str,
    verb: &str,
    input: &OpInput,
    now: OffsetDateTime,
    new_id: String,
) -> Result<OpOutput, CloudError> {
    let method = input.method.as_str();
    let refuse = |status, code: &str, message: &str| Ok(error(method, status, code, message));
    let lease = read(crud, sb, key, now);
    let given = header(input, "x-ms-lease-id").unwrap_or_default();
    let proposed = header(input, "x-ms-proposed-lease-id");
    if proposed.is_some_and(|p| !is_guid(p)) {
        return refuse(
            400,
            "InvalidHeaderValue",
            "The proposed lease ID is not a GUID.",
        );
    }
    let matches = lease.id.eq_ignore_ascii_case(given);
    let mismatch = || {
        refuse(
            409,
            "LeaseIdMismatchWithLeaseOperation",
            "The lease ID specified did not match the lease ID for the resource.",
        )
    };
    let absent = || {
        refuse(
            409,
            "LeaseNotPresentWithLeaseOperation",
            "There is currently no lease on the resource.",
        )
    };
    let at = unix(now);
    let (status, id, time) = match verb {
        "AcquireLease" => {
            let duration = header(input, "x-ms-lease-duration")
                .and_then(|d| d.parse::<i64>().ok())
                .unwrap_or(0);
            if duration != -1 && !(15..=60).contains(&duration) {
                return refuse(
                    400,
                    "InvalidHeaderValue",
                    "The lease duration must be -1 or between 15 and 60 seconds.",
                );
            }
            match lease.state {
                State::Breaking => {
                    return refuse(
                        409,
                        "LeaseIsBreakingAndCannotBeAcquired",
                        "The lease is breaking and cannot be acquired.",
                    )
                }
                State::Leased if !proposed.is_some_and(|p| p.eq_ignore_ascii_case(&lease.id)) => {
                    return refuse(
                        409,
                        "LeaseAlreadyPresent",
                        "There is already a lease present.",
                    )
                }
                _ => {}
            }
            let id = proposed.map(str::to_string).unwrap_or(new_id);
            save(
                crud,
                sb,
                key,
                json!({"id": id, "duration": duration, "started": at}),
            )?;
            (201, Some(id), None)
        }
        "RenewLease" => {
            if lease.state == State::Available {
                return absent();
            }
            if !matches {
                return mismatch();
            }
            if matches!(lease.state, State::Breaking | State::Broken) {
                return refuse(
                    409,
                    "LeaseIsBrokenAndCannotBeRenewed",
                    "The lease has been broken and cannot be renewed.",
                );
            }
            save(
                crud,
                sb,
                key,
                json!({"id": lease.id, "duration": lease.duration, "started": at}),
            )?;
            (200, Some(lease.id.clone()), None)
        }
        "ChangeLease" => {
            let Some(next) = proposed else {
                return refuse(
                    400,
                    "MissingRequiredHeader",
                    "x-ms-proposed-lease-id is required.",
                );
            };
            if lease.state != State::Leased {
                return absent();
            }
            if !matches && !lease.id.eq_ignore_ascii_case(next) {
                return mismatch();
            }
            let body = json!({"id": next, "duration": lease.duration, "started": lease.started});
            save(crud, sb, key, body)?;
            (200, Some(next.to_string()), None)
        }
        "ReleaseLease" => {
            if lease.state == State::Available {
                return absent();
            }
            if !matches {
                return mismatch();
            }
            remove(crud, sb, key);
            (200, None, None)
        }
        _ => {
            if lease.state == State::Available {
                return absent();
            }
            let remaining = match (lease.breaking_until, lease.duration) {
                (Some(u), _) => (u - at).max(0.0),
                (None, -1) => f64::INFINITY,
                (None, d) => (lease.started + d as f64 - at).max(0.0),
            };
            let period = header(input, "x-ms-lease-break-period")
                .and_then(|p| p.parse::<u32>().ok())
                .map(|p| f64::from(p.min(60)).min(remaining))
                .unwrap_or(if remaining.is_finite() {
                    remaining
                } else {
                    0.0
                });
            let body = json!({"id": lease.id, "duration": lease.duration,
                "started": lease.started, "breaking_until": at + period});
            save(crud, sb, key, body)?;
            (202, None, Some(period.ceil() as u64))
        }
    };
    let mut out = OpOutput::empty(status);
    out.headers.push(("x-ms-version".into(), VERSION.into()));
    if let Some(id) = id {
        out.headers.push(("x-ms-lease-id".into(), id));
    }
    if let Some(t) = time {
        out.headers.push(("x-ms-lease-time".into(), t.to_string()));
    }
    Ok(out)
}
