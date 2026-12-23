//! Recent calls, kept for `GET /_mcle/requests`. Metadata only: never bodies, headers,
//! query strings or credentials.

use mcle_core::coverage::CoverageEntry;
use mcle_sdk::{FidelityLevel, ResourceExtractor};
use serde::Serialize;
use std::collections::VecDeque;
use std::sync::{Mutex, MutexGuard};
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

/// Entries kept across all sandboxes; the oldest is dropped first.
pub(crate) const CAPACITY: usize = 5000;
const MAX_FIELD: usize = 512;

#[derive(Clone, Debug, Serialize)]
pub(crate) struct RequestRecord {
    pub time: String,
    pub request_id: String,
    pub sandbox: String,
    pub cloud: String,
    pub service: String,
    pub op: String,
    pub level: FidelityLevel,
    pub status: u16,
    pub outcome: String,
    pub principal: String,
    pub resource: Option<String>,
    pub duration_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
}

#[derive(Debug, Default)]
pub(crate) struct RequestLog {
    entries: Mutex<VecDeque<RequestRecord>>,
}

impl RequestLog {
    fn lock(&self) -> MutexGuard<'_, VecDeque<RequestRecord>> {
        self.entries.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn push(
        &self,
        e: &CoverageEntry,
        principal: &str,
        resource: Option<&str>,
        now: OffsetDateTime,
        duration_ms: u64,
    ) {
        let record = RequestRecord {
            time: now.format(&Rfc3339).unwrap_or_default(),
            request_id: e.request_id.clone(),
            sandbox: clip(&e.sandbox),
            cloud: e.cloud.clone(),
            service: e.service.clone(),
            op: clip(&e.op),
            level: e.level,
            status: e.status,
            outcome: clip(&e.outcome),
            principal: redact(principal),
            resource: resource.map(redact),
            duration_ms,
            via: e.via.as_deref().map(redact),
        };
        let mut g = self.lock();
        if g.len() == CAPACITY {
            g.pop_front();
        }
        g.push_back(record);
    }

    /// The last `limit` entries of `sandbox` that `keep` accepts, oldest first.
    pub fn recent(
        &self,
        sandbox: &str,
        limit: usize,
        keep: impl Fn(&RequestRecord) -> bool,
    ) -> Vec<RequestRecord> {
        let g = self.lock();
        let mut out: Vec<RequestRecord> = g
            .iter()
            .rev()
            .filter(|r| r.sandbox == sandbox && keep(r))
            .take(limit)
            .cloned()
            .collect();
        out.reverse();
        out
    }

    pub fn reset(&self, sandbox: Option<&str>) {
        let mut g = self.lock();
        match sandbox {
            Some(s) => g.retain(|r| r.sandbox != s),
            None => g.clear(),
        }
    }
}

/// Whether the extractor reads a value that is itself a credential.
pub(crate) fn extracts_secret(x: &ResourceExtractor) -> bool {
    let name = match x {
        ResourceExtractor::Scope => return false,
        ResourceExtractor::PathParam(p)
        | ResourceExtractor::QueryParam(p)
        | ResourceExtractor::BodyField(p)
        | ResourceExtractor::Template(p) => p.to_ascii_lowercase(),
    };
    name.contains("token") || name.contains("password")
}

fn redact(s: &str) -> String {
    // OCI session tokens travel in the key ID, and a bare JWT can stand in for a principal.
    if s.contains("ST$") || (s.starts_with("eyJ") && s.matches('.').count() >= 2) {
        return "redacted".into();
    }
    // A URL's query string may carry a signature.
    let s = match s.split_once('?') {
        Some((head, _)) if head.contains("://") => head,
        _ => s,
    };
    clip(s)
}

fn clip(s: &str) -> String {
    s.chars().take(MAX_FIELD).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use mcle_sdk::Plane;

    fn entry(sandbox: &str, op: &str) -> CoverageEntry {
        CoverageEntry {
            request_id: "r".into(),
            sandbox: sandbox.into(),
            cloud: "aws".into(),
            service: "s3".into(),
            op: op.into(),
            level: FidelityLevel::L2,
            plane: Plane::Data,
            outcome: "ok".into(),
            status: 200,
            iam: "allow".into(),
            fault: None,
            via: None,
        }
    }

    #[test]
    fn bounded_and_sandbox_scoped() {
        let log = RequestLog::default();
        let now = OffsetDateTime::UNIX_EPOCH;
        log.push(&entry("other", "First"), "p", None, now, 0);
        for i in 0..CAPACITY {
            log.push(&entry("a", &i.to_string()), "p", None, now, 0);
        }
        assert!(log.recent("other", 10, |_| true).is_empty());
        let last: Vec<String> = log
            .recent("a", 2, |_| true)
            .into_iter()
            .map(|r| r.op)
            .collect();
        assert_eq!(
            last,
            [(CAPACITY - 2).to_string(), (CAPACITY - 1).to_string()]
        );
        log.reset(Some("a"));
        assert!(log.recent("a", 10, |_| true).is_empty());
    }

    #[test]
    fn redacts_credentials_and_signatures() {
        assert_eq!(redact("ST$eyJ.a.b"), "redacted");
        assert_eq!(redact("eyJhbGci.eyJzdWIi.sig"), "redacted");
        assert_eq!(redact("https://h/q?X-Amz-Signature=abc"), "https://h/q");
        assert_eq!(redact("bucket/what?.txt"), "bucket/what?.txt");
        assert!(extracts_secret(&ResourceExtractor::QueryParam(
            "configuration_token"
        )));
        assert!(!extracts_secret(&ResourceExtractor::BodyField("SecretId")));
    }
}
