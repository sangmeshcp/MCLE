use crate::{Error, FaultRule, Level};
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;
use mcle_core::coverage::CoverageEntry;
use mcle_gateway::Gateway;
use mcle_sdk::{FidelityLevel, Plane};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

const DEFAULT_SANDBOX: &str = "default";
const SANDBOX_HEADER: &str = "x-mcle-sandbox";

/// An operation the emulator did not emulate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Gap {
    pub cloud: String,
    pub service: String,
    pub op: String,
    pub level: FidelityLevel,
    pub status: u16,
    pub calls: usize,
}

impl fmt::Display for Gap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let why = if self.level == FidelityLevel::L0 {
            "not implemented"
        } else {
            "stored only (L1)"
        };
        write!(
            f,
            "{}/{}/{}: {why}, {} call(s)",
            self.cloud, self.service, self.op, self.calls
        )
    }
}

fn is_gap(e: &CoverageEntry, level: Level) -> bool {
    // MCLE records unknown services and refused options as L0.
    e.level == FidelityLevel::L0
        || (level == Level::L2 && e.level == FidelityLevel::L1 && e.plane == Plane::Data)
}

#[derive(Default)]
struct Judged {
    /// Calls made in the default sandbox before this sandbox existed.
    baseline: BTreeSet<String>,
    seen: BTreeMap<String, CoverageEntry>,
}

/// Reads and controls an instance, or one sandbox of it.
pub struct Client {
    url: String,
    gateway: Arc<Gateway>,
    http: hyper_util::client::legacy::Client<HttpConnector, Full<Bytes>>,
    sandbox: Option<(String, String)>,
    env: Option<BTreeMap<String, String>>,
    judged: Mutex<Judged>,
}

impl Client {
    pub(crate) fn new(url: String, gateway: Arc<Gateway>) -> Self {
        Client {
            url,
            gateway,
            http: hyper_util::client::legacy::Client::builder(TokioExecutor::new()).build_http(),
            sandbox: None,
            env: None,
            judged: Mutex::default(),
        }
    }

    #[cfg(test)]
    pub(crate) fn gateway(&self) -> &Gateway {
        &self.gateway
    }

    /// The HTTP endpoint; the same port serves HTTPS.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// The CA certificate to trust for HTTPS.
    pub fn ca_pem(&self) -> Option<&str> {
        self.gateway.ca_pem()
    }

    pub fn sandbox_id(&self) -> Option<&str> {
        self.sandbox.as_ref().map(|(id, _)| id.as_str())
    }

    /// The AWS access key that routes to this sandbox, or `test`.
    pub fn access_key(&self) -> &str {
        self.sandbox.as_ref().map_or("test", |(_, key)| key)
    }

    async fn call(
        &self,
        method: &str,
        path: &str,
        query: &[(&str, &str)],
        sandbox: Option<&str>,
    ) -> Result<Value, Error> {
        let mut url = format!("{}/_mcle/{path}", self.url);
        for (i, (k, v)) in query.iter().enumerate() {
            url.push(if i == 0 { '?' } else { '&' });
            url.push_str(&format!("{}={}", encode(k), encode(v)));
        }
        let fail = |e: &dyn fmt::Display| Error::Request(format!("{method} /_mcle/{path}: {e}"));
        let mut req = http::Request::builder().method(method).uri(url);
        if let Some(sb) = sandbox {
            req = req.header(SANDBOX_HEADER, sb);
        }
        let req = req.body(Full::default()).map_err(|e| fail(&e))?;
        let res = self.http.request(req).await.map_err(|e| fail(&e))?;
        let status = res.status();
        let body = res
            .into_body()
            .collect()
            .await
            .map_err(|e| fail(&e))?
            .to_bytes();
        if !status.is_success() {
            return Err(fail(&format!(
                "HTTP {status}: {}",
                String::from_utf8_lossy(&body).trim()
            )));
        }
        serde_json::from_slice(&body).map_err(|e| fail(&e))
    }

    /// The sandboxes this client reads: all of its own, or the default one for the instance.
    fn scopes(&self) -> Vec<&str> {
        match &self.sandbox {
            // Clients of clouds other than AWS land in the default sandbox.
            Some((id, _)) => vec![id, DEFAULT_SANDBOX],
            None => vec![DEFAULT_SANDBOX],
        }
    }

    async fn rows(&self, path: &str, filters: &[(&str, &str)]) -> Result<Vec<Value>, Error> {
        let mut rows = Vec::new();
        for scope in self.scopes() {
            if let Value::Array(page) = self.call("GET", path, filters, Some(scope)).await? {
                rows.extend(page);
            }
        }
        Ok(rows)
    }

    /// Queue and stream contents, read without consuming them. Filters are those of
    /// `GET /_mcle/messages`, such as `("service", "sqs")`.
    pub async fn messages(&self, filters: &[(&str, &str)]) -> Result<Vec<Value>, Error> {
        self.rows("messages", filters).await
    }

    /// Function calls.
    pub async fn invocations(&self, filters: &[(&str, &str)]) -> Result<Vec<Value>, Error> {
        self.rows("invocations", filters).await
    }

    /// Email and SMS the emulator captured and did not send, oldest first.
    pub async fn mailbox(&self) -> Result<Vec<Value>, Error> {
        self.rows("mailbox", &[]).await
    }

    /// Recent API calls.
    pub async fn requests(&self, filters: &[(&str, &str)]) -> Result<Vec<Value>, Error> {
        self.rows("requests", filters).await
    }

    /// The client variables that point SDKs and child processes at this instance or sandbox.
    /// Nothing is written to this process's environment.
    pub async fn env(&self) -> Result<BTreeMap<String, String>, Error> {
        if let Some(env) = &self.env {
            return Ok(env.clone());
        }
        let v = self.call("GET", "env", &[], None).await?;
        serde_json::from_value(v).map_err(|e| Error::Request(e.to_string()))
    }

    /// Deletes resources and recorded calls. Calls made so far are still judged.
    pub async fn reset(&self) -> Result<(), Error> {
        self.collect();
        match &self.sandbox {
            Some(_) => {
                for scope in self.scopes() {
                    self.call("POST", "reset", &[], Some(scope)).await?;
                }
            }
            None => {
                self.call("POST", "reset", &[], None).await?;
            }
        }
        self.judged().baseline.clear();
        Ok(())
    }

    /// A new sandbox, deleted by [`Client::close`] or with the instance. AWS clients using
    /// [`Client::access_key`] land in it; other clouds' clients must send `x-mcle-sandbox`,
    /// or else their calls from now on are judged from the default sandbox.
    pub async fn sandbox(&self) -> Result<Client, Error> {
        let made = self.call("POST", "sandboxes", &[], None).await?;
        let text = |k: &str| made[k].as_str().unwrap_or_default().to_string();
        let mut child = Client::new(self.url.clone(), self.gateway.clone());
        child.env = serde_json::from_value(json!(made["env"])).ok();
        child.sandbox = Some((text("id"), text("access_key")));
        let baseline = self
            .gateway
            .coverage()
            .entries(Some(DEFAULT_SANDBOX))
            .into_iter()
            .map(|e| e.request_id)
            .collect();
        child.judged().baseline = baseline;
        Ok(child)
    }

    /// Deletes this sandbox. Does nothing for the instance client.
    pub async fn close(self) -> Result<(), Error> {
        if let Some((id, _)) = &self.sandbox {
            self.call("DELETE", &format!("sandboxes/{id}"), &[], None)
                .await?;
        }
        Ok(())
    }

    /// Moves a fixed clock forward, for the whole instance.
    pub fn advance_clock(&self, by: Duration) -> Result<(), Error> {
        let clock = &self.gateway.host().clock;
        let before = clock.now();
        let by = by.try_into().map_err(|_| {
            Error::Request("the duration is too large to advance the clock by".into())
        })?;
        clock.advance(by);
        if !by.is_zero() && clock.now() - before != by {
            return Err(Error::RealClock);
        }
        Ok(())
    }

    /// Adds fault rules to the whole instance.
    pub fn add_faults(&self, rules: Vec<FaultRule>) {
        self.gateway.faults().add(rules);
    }

    /// The instance's fault rules.
    pub fn faults(&self) -> Vec<FaultRule> {
        self.gateway.faults().list()
    }

    pub fn clear_faults(&self) {
        self.gateway.faults().set(Vec::new());
    }

    fn judged(&self) -> MutexGuard<'_, Judged> {
        self.judged.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn collect(&self) {
        let coverage = self.gateway.coverage();
        let entries = match &self.sandbox {
            Some((id, _)) => {
                let mut own = coverage.entries(Some(id));
                own.extend(coverage.entries(Some(DEFAULT_SANDBOX)));
                own
            }
            None => coverage.entries(None),
        };
        let mut judged = self.judged();
        for e in entries {
            if !judged.baseline.contains(&e.request_id) {
                judged.seen.insert(e.request_id.clone(), e);
            }
        }
    }

    /// Calls that were not emulated at `level`: every call of the instance, or for a sandbox
    /// its own calls and those made in the default sandbox since it was created.
    pub fn gaps(&self, level: Level) -> Vec<Gap> {
        self.collect();
        let mut counts = BTreeMap::new();
        for e in self.judged().seen.values().filter(|e| is_gap(e, level)) {
            let key = (
                e.cloud.clone(),
                e.service.clone(),
                e.op.clone(),
                e.level,
                e.status,
            );
            *counts.entry(key).or_insert(0usize) += 1;
        }
        counts
            .into_iter()
            .map(|((cloud, service, op, level, status), calls)| Gap {
                cloud,
                service,
                op,
                level,
                status,
                calls,
            })
            .collect()
    }

    /// Panics, naming the operations, if a call was not emulated at `level`, or if no call
    /// was recorded at all (use [`Client::gaps`] where that is expected).
    #[track_caller]
    pub fn assert_no_gaps(&self, level: Level) {
        let gaps = self.gaps(level);
        if !gaps.is_empty() {
            let lines: Vec<String> = gaps.iter().map(|g| format!("  {g}")).collect();
            panic!(
                "MCLE did not emulate {} operation(s) at {level:?}:\n{}",
                gaps.len(),
                lines.join("\n")
            );
        }
        assert!(
            !self.judged().seen.is_empty(),
            "MCLE recorded no calls here, so there is nothing to judge: check that the code \
             under test uses this instance (and, for a sandbox, its access key or the \
             {SANDBOX_HEADER} header)"
        );
    }
}

fn encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                char::from(b).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_only_data_operations_are_l2_gaps() {
        let entry = |level, plane| CoverageEntry {
            request_id: "r".into(),
            sandbox: DEFAULT_SANDBOX.into(),
            cloud: "aws".into(),
            service: "s".into(),
            op: "Op".into(),
            level,
            plane,
            outcome: "ok".into(),
            status: 200,
            iam: "allow".into(),
            fault: None,
            via: None,
        };
        let stored = entry(FidelityLevel::L1, Plane::Data);
        assert!(is_gap(&stored, Level::L2) && !is_gap(&stored, Level::L1));
        assert!(!is_gap(
            &entry(FidelityLevel::L1, Plane::Control),
            Level::L2
        ));
    }
}
