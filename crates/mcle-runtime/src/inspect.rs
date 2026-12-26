//! Finished calls, kept in memory for `/_mcle/invocations`. Like [`Functions`] the history
//! belongs to one instance. Function environment variables are never captured, and credentials are redacted.

use crate::redact::Redactor;
use crate::{Functions, Invocation, Outcome};
use bytes::Bytes;
use mcle_sdk::inspect::InspectedInvocation;
use mcle_sdk::{CloudId, RequestContext, SandboxId};
use std::collections::VecDeque;
use std::sync::{Mutex, MutexGuard};
use time::OffsetDateTime;

/// Calls kept across all sandboxes; the oldest is dropped first.
const KEEP: usize = 200;
/// Bytes kept of each payload, result and log.
const CAPTURE: usize = 64 * 1024;

/// Who started a call, which decides where it shows up.
#[derive(Clone, Debug)]
pub struct Origin {
    pub sandbox: SandboxId,
    pub cloud: CloudId,
    pub service: &'static str,
    pub time: OffsetDateTime,
}

#[derive(Default)]
pub(crate) struct History(Mutex<VecDeque<(Origin, InspectedInvocation)>>);

impl History {
    fn lock(&self) -> MutexGuard<'_, VecDeque<(Origin, InspectedInvocation)>> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }
}

impl Functions {
    /// [`Functions::invoke`], captured for inspection.
    pub async fn invoke_in(&self, origin: Origin, inv: &Invocation) -> Outcome {
        let out = self.invoke(inv).await;
        // Credentials go before anything is cut, so a clipped value cannot slip through.
        let mut redactor = Redactor::default();
        let payload = redactor.event(&inv.payload);
        let result = redactor.event(&out.payload);
        let (payload, result) = (redactor.scrub(payload), redactor.scrub(result));
        let logs = redactor.scrub_text(&out.logs);
        let mut truncated = false;
        let mut clip = |b: &[u8]| {
            truncated |= b.len() > CAPTURE;
            b[..b.len().min(CAPTURE)].to_vec()
        };
        // The end of a log explains a failure best.
        let logs = logs.as_bytes();
        let tail = &logs[logs.len().saturating_sub(CAPTURE)..];
        let mut record = InspectedInvocation::default();
        record.function = inv.arn.clone();
        record.request_id = out.request_id.clone();
        record.time = Some(origin.time);
        record.payload = clip(&payload);
        record.result = clip(&result);
        record.error = out.error.as_deref().map(|e| redactor.scrub_text(e));
        record.logs = String::from_utf8_lossy(tail).into_owned();
        record.duration_ms = u64::try_from(out.duration.as_millis()).unwrap_or(u64::MAX);
        record.truncated = truncated || logs.len() > CAPTURE;
        let mut history = self.history.lock();
        if history.len() == KEEP {
            history.pop_front();
        }
        history.push_back((origin, record));
        out
    }

    /// [`Functions::invoke_target`], captured for inspection. `origin` names the service that
    /// owns the function.
    pub async fn invoke_target_in(
        &self,
        origin: Origin,
        kind: &str,
        ctx: &RequestContext,
        reference: &str,
        payload: Bytes,
    ) -> Option<Outcome> {
        let resolver = self.targets.read().ok()?.get(kind)?.clone();
        let inv = resolver(ctx, reference, payload)?;
        Some(self.invoke_in(origin, &inv).await)
    }

    /// Captured calls of one service's functions in `sandbox`, oldest first.
    pub fn history(
        &self,
        cloud: &CloudId,
        service: &str,
        sandbox: &SandboxId,
    ) -> Vec<InspectedInvocation> {
        self.history
            .lock()
            .iter()
            .filter(|(o, _)| o.cloud == *cloud && o.service == service && o.sandbox == *sandbox)
            .map(|(_, r)| r.clone())
            .collect()
    }

    /// Forgets the calls of one service, on a reset. Containers of the sandbox go with them.
    pub fn forget_history(&self, cloud: &CloudId, service: &str, sandbox: Option<&SandboxId>) {
        if let Some(c) = &self.containers {
            c.host().forget(sandbox);
        }
        self.history.lock().retain(|(o, _)| {
            o.cloud != *cloud || o.service != service || sandbox.is_some_and(|s| o.sandbox != *s)
        });
    }
}
