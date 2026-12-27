#![forbid(unsafe_code)]

use mcle_sdk::{AuthzEvaluator, AuthzRequest, CloudId, Decision, IamMode, PolicySet};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Arc, Mutex, RwLock};

#[derive(Debug)]
pub struct AllowAll(pub CloudId);

impl AuthzEvaluator for AllowAll {
    fn cloud(&self) -> CloudId {
        self.0.clone()
    }
    fn evaluate(&self, _req: &AuthzRequest, _p: &PolicySet) -> Decision {
        Decision::Allow {
            matched: vec!["mcle:no-evaluator".into()],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outcome {
    pub decision: Decision,
    pub blocked: bool,
    pub label: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Explain {
    pub request: AuthzRequest,
    pub outcome: Outcome,
    /// The other checks of the same request, when it needed several.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub also: Vec<Explain>,
}

fn judged(mut request: AuthzRequest, decision: Decision, mode: IamMode) -> Explain {
    // For the evaluator alone, such as a one-time code: never kept or explained.
    request
        .context
        .retain(|k, _| !k.starts_with("mcle:secret:"));
    let allow = decision.is_allow();
    let label = match (mode, allow) {
        (IamMode::Off, _) => "off",
        (_, true) => "allow",
        (IamMode::Enforce, false) => "deny",
        (_, false) => "would-deny",
    };
    Explain {
        request,
        outcome: Outcome {
            decision,
            blocked: !allow && mode == IamMode::Enforce,
            label: label.into(),
        },
        also: Vec::new(),
    }
}

pub trait PolicySource: Send + Sync {
    fn policies(&self, req: &AuthzRequest) -> PolicySet;
}

pub struct IamEngine {
    mode: RwLock<IamMode>,
    evaluators: RwLock<HashMap<CloudId, Arc<dyn AuthzEvaluator>>>,
    sources: RwLock<Vec<Arc<dyn PolicySource>>>,
    explain: Mutex<(VecDeque<String>, BTreeMap<String, Explain>)>,
    explain_cap: usize,
    findings: Mutex<Vec<Explain>>,
}

impl IamEngine {
    pub fn new(mode: IamMode) -> Self {
        IamEngine {
            mode: RwLock::new(mode),
            evaluators: RwLock::new(HashMap::new()),
            sources: RwLock::new(Vec::new()),
            explain: Mutex::new((VecDeque::new(), BTreeMap::new())),
            explain_cap: 10_000,
            findings: Mutex::new(Vec::new()),
        }
    }

    pub fn mode(&self) -> IamMode {
        self.mode.read().map(|m| *m).unwrap_or_default()
    }

    pub fn set_mode(&self, m: IamMode) {
        if let Ok(mut g) = self.mode.write() {
            *g = m;
        }
    }

    pub fn register(&self, e: Arc<dyn AuthzEvaluator>) {
        if let Ok(mut g) = self.evaluators.write() {
            g.insert(e.cloud(), e);
        }
    }

    pub fn add_source(&self, s: Arc<dyn PolicySource>) {
        if let Ok(mut g) = self.sources.write() {
            g.push(s);
        }
    }

    pub fn authorize(&self, request_id: &str, req: AuthzRequest) -> Outcome {
        let entry = self.evaluate(req);
        let outcome = entry.outcome.clone();
        self.remember(request_id, entry);
        outcome
    }

    /// Evaluates every check one request needs and records them together. The answer is the
    /// first refusal, or else the first check, and its index.
    ///
    /// `requests` must not be empty.
    pub fn authorize_all(&self, request_id: &str, requests: Vec<AuthzRequest>) -> (Outcome, usize) {
        let mut checks: Vec<Explain> = requests.into_iter().map(|r| self.evaluate(r)).collect();
        if checks.is_empty() {
            let refused = Outcome {
                decision: Decision::Deny {
                    reason: "nothing was checked".into(),
                    matched: vec![],
                },
                blocked: true,
                label: "deny".into(),
            };
            return (refused, 0);
        }
        let at = checks
            .iter()
            .position(|c| !c.outcome.decision.is_allow())
            .unwrap_or(0);
        let mut entry = checks.remove(at);
        entry.also = checks;
        let outcome = entry.outcome.clone();
        self.remember(request_id, entry);
        (outcome, at)
    }

    /// Records a refusal made without asking an evaluator.
    pub fn refuse(&self, request_id: &str, req: AuthzRequest, reason: String) -> Outcome {
        let mode = self.mode();
        let decision = match mode {
            IamMode::Off => Decision::Allow { matched: vec![] },
            _ => Decision::Deny {
                reason,
                matched: vec![],
            },
        };
        let entry = judged(req, decision, mode);
        if !entry.outcome.decision.is_allow() {
            self.find(&entry);
        }
        let outcome = entry.outcome.clone();
        self.remember(request_id, entry);
        outcome
    }

    fn evaluate(&self, req: AuthzRequest) -> Explain {
        let mode = self.mode();
        let decision = if mode == IamMode::Off {
            Decision::Allow { matched: vec![] }
        } else {
            let ev = self
                .evaluators
                .read()
                .ok()
                .and_then(|g| g.get(&req.cloud).cloned());
            let mut policies = PolicySet::default();
            if let Ok(srcs) = self.sources.read() {
                for s in srcs.iter() {
                    policies.policies.extend(s.policies(&req).policies);
                }
            }
            match ev {
                Some(e) => e.evaluate(&req, &policies),
                None => AllowAll(req.cloud.clone()).evaluate(&req, &policies),
            }
        };
        let entry = judged(req, decision, mode);
        if !entry.outcome.decision.is_allow() {
            self.find(&entry);
        }
        entry
    }

    fn find(&self, entry: &Explain) {
        if let Ok(mut f) = self.findings.lock() {
            f.push(entry.clone());
        }
    }

    fn remember(&self, request_id: &str, entry: Explain) {
        if let Ok(mut g) = self.explain.lock() {
            let (order, map) = &mut *g;
            order.push_back(request_id.to_string());
            map.insert(request_id.to_string(), entry);
            while order.len() > self.explain_cap {
                if let Some(old) = order.pop_front() {
                    map.remove(&old);
                }
            }
        }
    }

    pub fn explain(&self, request_id: &str) -> Option<Explain> {
        self.explain.lock().ok()?.1.get(request_id).cloned()
    }

    pub fn findings(&self) -> Vec<Explain> {
        self.findings.lock().map(|f| f.clone()).unwrap_or_default()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use mcle_sdk::{Principal, Scope};

    struct DenyAll;
    impl AuthzEvaluator for DenyAll {
        fn cloud(&self) -> CloudId {
            CloudId::AWS
        }
        fn evaluate(&self, _r: &AuthzRequest, _p: &PolicySet) -> Decision {
            Decision::Deny {
                reason: "implicit".into(),
                matched: vec![],
            }
        }
    }

    fn req() -> AuthzRequest {
        AuthzRequest {
            cloud: CloudId::AWS,
            principal: Principal::anonymous(),
            action: "s3:GetObject".into(),
            resource: None,
            scope: Scope::Aws {
                account: "1".into(),
                region: "r".into(),
            },
            context: BTreeMap::new(),
        }
    }

    #[test]
    fn modes() {
        let e = IamEngine::new(IamMode::Audit);
        e.register(Arc::new(DenyAll));
        let o = e.authorize("r1", req());
        assert!(!o.blocked);
        assert_eq!(o.label, "would-deny");
        e.set_mode(IamMode::Enforce);
        assert!(e.authorize("r2", req()).blocked);
        e.set_mode(IamMode::Off);
        assert_eq!(e.authorize("r3", req()).label, "off");
        assert_eq!(e.explain("r2").unwrap().outcome.label, "deny");
    }

    #[test]
    fn several_checks_are_recorded_together() {
        struct Only(&'static str);
        impl AuthzEvaluator for Only {
            fn cloud(&self) -> CloudId {
                CloudId::AWS
            }
            fn evaluate(&self, r: &AuthzRequest, _p: &PolicySet) -> Decision {
                match r.action == self.0 {
                    true => Decision::Allow { matched: vec![] },
                    false => Decision::Deny {
                        reason: "implicit".into(),
                        matched: vec![],
                    },
                }
            }
        }
        let e = IamEngine::new(IamMode::Enforce);
        e.register(Arc::new(Only("s3:GetObject")));
        let put = AuthzRequest {
            action: "s3:PutObject".into(),
            ..req()
        };
        let (o, at) = e.authorize_all("r", vec![req(), put]);
        assert!(o.blocked && at == 1);
        let explained = e.explain("r").unwrap();
        assert_eq!(explained.request.action, "s3:PutObject");
        assert_eq!(explained.also.len(), 1);
        assert!(explained.also[0].outcome.decision.is_allow());
        assert!(e.authorize_all("none", vec![]).0.blocked);
    }

    #[test]
    fn findings_survive_explain_cache_eviction() {
        let mut e = IamEngine::new(IamMode::Audit);
        e.explain_cap = 2;
        e.register(Arc::new(DenyAll));
        e.authorize("denied-1", req());
        e.set_mode(IamMode::Off);
        for i in 0..5 {
            e.authorize(&format!("allowed-{i}"), req());
        }
        assert!(e.explain("denied-1").is_none());
        assert_eq!(e.findings().len(), 1);
        assert_eq!(e.findings()[0].outcome.label, "would-deny");
    }
}
