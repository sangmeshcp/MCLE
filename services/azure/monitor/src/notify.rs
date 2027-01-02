//! What an action group sends, and to whom.

use mcle_engine_mail::{Channel, Limits, MailEngine, Outbound, Outcome};
use mcle_engine_pubsub::{Push, Pusher, Retry};
use mcle_sdk::{Host, SandboxId, Scope};
use serde_json::{json, Value};

const SERVICE: &str = "monitor";
const FROM: &str = "azure-noreply@microsoft.com";
const LIMITS: Limits = Limits {
    bytes: 256 * 1024,
    recipients: 1,
};

/// Receiver lists that take an HTTP call, and the member holding the URL.
const CALLED: [(&str, &str); 4] = [
    ("webhookReceivers", "serviceUri"),
    ("logicAppReceivers", "callbackUrl"),
    ("azureFunctionReceivers", "httpTriggerUrl"),
    ("automationRunbookReceivers", "serviceUri"),
];

/// A notice in the forms the receivers take.
pub struct Notice {
    pub subject: String,
    pub text: String,
    /// The common alert schema.
    pub common: Value,
    /// What a receiver that has not asked for the common schema gets.
    pub plain: Value,
}

pub enum Target {
    Call { url: String, body: String },
    Mail(Box<Outbound>),
}

pub struct Delivery {
    pub mechanism: &'static str,
    pub name: String,
    /// `None` when MCLE has no way to deliver to this kind of receiver.
    pub target: Option<Target>,
}

/// One delivery per receiver in `lists`, an object holding the receiver lists of a group.
pub fn deliveries(lists: &Value, notice: &Notice) -> Vec<Delivery> {
    let mut out = Vec::new();
    for (list, mechanism) in [
        ("emailReceivers", "Email"),
        ("smsReceivers", "Sms"),
        ("webhookReceivers", "Webhook"),
        ("logicAppReceivers", "LogicApp"),
        ("azureFunctionReceivers", "AzureFunction"),
        ("automationRunbookReceivers", "AutomationRunbook"),
        ("itsmReceivers", "Itsm"),
        ("azureAppPushReceivers", "AzureAppPush"),
        ("voiceReceivers", "Voice"),
        ("armRoleReceivers", "ArmRole"),
        ("eventHubReceivers", "EventHub"),
    ] {
        for r in lists[list].as_array().into_iter().flatten() {
            let text = |k: &str| r[k].as_str().unwrap_or_default().to_string();
            let target = match list {
                "emailReceivers" => Some(Target::Mail(Box::new(Outbound {
                    from: FROM.into(),
                    to: vec![text("emailAddress")],
                    subject: Some(notice.subject.clone()),
                    text: Some(notice.text.clone()),
                    ..Outbound::default()
                }))),
                "smsReceivers" => Some(Target::Mail(Box::new(Outbound {
                    channel: Channel::Sms,
                    from: "Azure".into(),
                    to: vec![format!("+{}{}", text("countryCode"), text("phoneNumber"))],
                    text: Some(notice.subject.clone()),
                    ..Outbound::default()
                }))),
                _ => CALLED
                    .iter()
                    .find(|(l, _)| *l == list)
                    .and_then(|(_, member)| r[*member].as_str())
                    .map(|url| {
                        let body = if r["useCommonAlertSchema"] == true {
                            &notice.common
                        } else {
                            &notice.plain
                        };
                        Target::Call {
                            url: url.to_string(),
                            body: body.to_string(),
                        }
                    }),
            };
            out.push(Delivery {
                mechanism,
                name: text("name"),
                target,
            });
        }
    }
    out
}

fn push(url: &str, body: &str) -> Push {
    Push {
        method: String::new(),
        url: url.to_string(),
        headers: vec![("content-type".into(), "application/json".into())],
        body: body.to_string(),
    }
}

#[derive(Clone)]
pub struct Sender {
    pub mail: MailEngine,
    pub pusher: Pusher,
    host: Host,
}

impl Sender {
    pub fn new(host: &Host) -> Self {
        Sender {
            mail: MailEngine::new(host),
            pusher: Pusher::new(host, "azure-monitor"),
            host: host.clone(),
        }
    }

    /// Captures a message in the mailbox; the error is why it was not accepted.
    fn capture(&self, sb: &SandboxId, scope: &Scope, message: &Outbound) -> Result<(), String> {
        self.mail
            .send(
                sb,
                scope,
                SERVICE,
                self.host.ids.uuid().to_string(),
                message.clone(),
                LIMITS,
                &|_| Outcome::Delivered,
            )
            .map(drop)
            .map_err(|e| format!("{e:?}"))
    }

    /// Sends without waiting for an answer.
    pub fn send(&self, sb: &SandboxId, scope: &Scope, deliveries: &[Delivery]) {
        for d in deliveries {
            match &d.target {
                Some(Target::Call { url, body }) => {
                    self.pusher.push(sb, push(url, body), Retry::default());
                }
                Some(Target::Mail(m)) => {
                    // A refused message leaves nothing to report it to.
                    let _ = self.capture(sb, scope, m);
                }
                None => {}
            }
        }
    }

    /// Sends and reports what became of each delivery.
    pub async fn test(
        &self,
        sb: &SandboxId,
        scope: &Scope,
        deliveries: Vec<Delivery>,
        at: &str,
    ) -> Vec<Value> {
        let mut out = Vec::new();
        for d in deliveries {
            let result = match &d.target {
                Some(Target::Call { url, body }) => {
                    let once = Retry {
                        retries: 0,
                        ..Retry::default()
                    };
                    let done = self.pusher.deliver(&push(url, body), once).await;
                    match (done.delivered, done.status) {
                        (true, _) => Ok(()),
                        (false, Some(s)) => Err(format!("the receiver answered {s}")),
                        (false, None) => Err("the receiver could not be reached".into()),
                    }
                }
                Some(Target::Mail(m)) => self.capture(sb, scope, m),
                None => Err("MCLE does not deliver this receiver type".into()),
            };
            let (status, detail) = match result {
                Ok(()) => ("Succeeded", String::new()),
                Err(e) => ("Failed", e),
            };
            out.push(
                json!({"MechanismType": d.mechanism, "Name": d.name, "Status": status,
                "SubState": status, "SendTime": at, "Detail": detail}),
            );
        }
        out
    }
}
