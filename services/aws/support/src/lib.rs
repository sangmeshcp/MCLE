#![forbid(unsafe_code)]

//! AWS Support cases as records: cases, their communications and attachments. Nobody answers
//! them.

#[path = "../gen/mod.rs"]
pub mod gen;

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    Scope, ServiceFacade, ServiceManifest, Store,
};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use time::format_description::well_known::Rfc3339;

const SEVERITIES: [(&str, &str); 5] = [
    ("low", "General guidance"),
    ("normal", "System impaired"),
    ("high", "Production system impaired"),
    ("urgent", "Production system down"),
    ("critical", "Business-critical system down"),
];

pub struct Support {
    host: Host,
    /// `{"case": CaseDetails, "created": seconds, "communications": […]}` by `account/caseId`.
    cases: Store<Value>,
    /// `{"expires": seconds, "ids": […]}` by `account/setId`.
    sets: Store<Value>,
    /// `{"fileName": …, "data": …}` by `account/attachmentId`.
    attachments: Store<Value>,
    lock: Mutex<()>,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Support {
        host: host.clone(),
        cases: Store::new(host.state.clone(), "support-cases"),
        sets: Store::new(host.state.clone(), "support-attachment-sets"),
        attachments: Store::new(host.state.clone(), "support-attachments"),
        lock: Mutex::new(()),
    })
}

fn fail(code: &str, message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code(code)
}

fn invalid(message: impl Into<String>) -> CloudError {
    fail("ValidationException", message)
}

/// A page of `items` under `member`, by `nextToken` and `maxResults`.
fn page(body: &Value, items: Vec<Value>, member: &str) -> Result<Value, CloudError> {
    let from = match body["nextToken"].as_str() {
        None => 0,
        Some(t) => t
            .parse::<usize>()
            .ok()
            .filter(|n| *n <= items.len())
            .ok_or_else(|| invalid("Invalid nextToken"))?,
    };
    let size = match body["maxResults"].as_u64() {
        None => 100,
        Some(n @ 10..=100) => n as usize,
        Some(_) => return Err(invalid("maxResults is between 10 and 100")),
    };
    let total = items.len();
    let mut out = json!({});
    out[member] = items.into_iter().skip(from).take(size).collect();
    if from + size < total {
        out["nextToken"] = json!((from + size).to_string());
    }
    Ok(out)
}

/// Whether `time` falls within `afterTime` and `beforeTime`.
fn within(body: &Value, time: &str) -> bool {
    body["afterTime"].as_str().is_none_or(|a| time >= a)
        && body["beforeTime"].as_str().is_none_or(|b| time <= b)
}

struct At<'a> {
    ctx: &'a RequestContext,
    account: String,
}

impl At<'_> {
    fn key(&self, id: &str) -> String {
        format!("{}/{id}", self.account)
    }
}

impl Support {
    fn case(&self, at: &At, id: &str) -> Result<Value, CloudError> {
        self.cases
            .get(&at.ctx.sandbox, &at.key(id))
            .ok_or_else(|| fail("CaseIdNotFound", format!("No case {id}")))
    }

    fn save(&self, at: &At, case: &Value) -> Result<(), CloudError> {
        let id = case["case"]["caseId"].as_str().unwrap_or_default();
        self.cases.put(&at.ctx.sandbox, &at.key(id), case)?;
        Ok(())
    }

    /// A communication from the caller, with the attachments of the set it names.
    fn communication(&self, at: &At, case_id: &str, body: &Value) -> Result<Value, CloudError> {
        let text = body["communicationBody"]
            .as_str()
            .filter(|t| !t.is_empty() && t.len() <= 8000)
            .ok_or_else(|| invalid("communicationBody is up to 8000 characters"))?;
        if !body["uploadIds"].is_null() {
            return Err(invalid("MCLE does not support uploadIds"));
        }
        let now = self.host.clock.now();
        let mut out = json!({
            "caseId": case_id,
            "body": text,
            "submittedBy": at.account,
            "timeCreated": now.format(&Rfc3339).unwrap_or_default(),
        });
        if let Some(set) = body["attachmentSetId"].as_str() {
            let record = self.set(at, set)?;
            let details: Vec<Value> = record["ids"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|id| {
                    let id = id.as_str()?;
                    let a = self.attachments.get(&at.ctx.sandbox, &at.key(id))?;
                    Some(json!({ "attachmentId": id, "fileName": a["fileName"] }))
                })
                .collect();
            out["attachmentSet"] = json!(details);
        }
        Ok(out)
    }

    fn set(&self, at: &At, id: &str) -> Result<Value, CloudError> {
        let record = self
            .sets
            .get(&at.ctx.sandbox, &at.key(id))
            .ok_or_else(|| fail("AttachmentSetIdNotFound", format!("No attachment set {id}")))?;
        if record["expires"].as_i64().unwrap_or(0) < self.host.clock.now().unix_timestamp() {
            return Err(fail("AttachmentSetExpired", "the attachment set expired"));
        }
        Ok(record)
    }

    fn run(&self, at: &At, op: &str, body: &Value) -> Result<Value, CloudError> {
        if body["dryRun"] == true {
            return Err(fail(
                "DryRunOperationException",
                "the request is a dry run, so nothing was done",
            ));
        }
        let sandbox = &at.ctx.sandbox;
        let now = self.host.clock.now();
        Ok(match op {
            "DescribeSeverityLevels" => {
                let levels: Vec<Value> = SEVERITIES
                    .iter()
                    .map(|(code, name)| json!({ "code": code, "name": name }))
                    .collect();
                json!({ "severityLevels": levels })
            }
            "CreateCase" => {
                let subject = body["subject"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| invalid("subject is required"))?;
                let severity = body["severityCode"].as_str().unwrap_or("low");
                if !SEVERITIES.iter().any(|(code, _)| *code == severity) {
                    return Err(invalid(format!("Unknown severityCode {severity}")));
                }
                let n = self.cases.list(sandbox, &format!("{}/", at.account)).len();
                let id = format!(
                    "case-{}-{}-{}",
                    at.account,
                    now.year(),
                    &self.host.ids.uuid().simple().to_string()[..16]
                );
                let first = self.communication(at, &id, body)?;
                let mut case = json!({
                    "caseId": id,
                    "displayId": (n + 1).to_string(),
                    "subject": subject,
                    "status": "unassigned",
                    "severityCode": severity,
                    "submittedBy": at.account,
                    "timeCreated": first["timeCreated"],
                    "ccEmailAddresses": body["ccEmailAddresses"].as_array().cloned()
                        .unwrap_or_default(),
                    "language": body["language"].as_str().unwrap_or("en"),
                });
                for member in ["serviceCode", "categoryCode"] {
                    if let Some(v) = body[member].as_str() {
                        case[member] = json!(v);
                    }
                }
                self.save(at, &json!({ "case": case, "communications": [first] }))?;
                json!({ "caseId": id })
            }
            "AddCommunicationToCase" => {
                let id = body["caseId"].as_str().unwrap_or_default();
                let mut record = self.case(at, id)?;
                let added = self.communication(at, id, body)?;
                if let Some(list) = record["communications"].as_array_mut() {
                    list.push(added);
                }
                if record["case"]["status"] == "resolved" {
                    record["case"]["status"] = json!("reopened");
                }
                self.save(at, &record)?;
                json!({ "result": true })
            }
            "DescribeCommunications" => {
                let record = self.case(at, body["caseId"].as_str().unwrap_or_default())?;
                // Newest first.
                let items = record["communications"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .rev()
                    .filter(|c| within(body, c["timeCreated"].as_str().unwrap_or_default()))
                    .cloned()
                    .collect();
                page(body, items, "communications")?
            }
            "DescribeCases" => {
                let records: Vec<Value> = match body["caseIdList"].as_array() {
                    Some(ids) if !ids.is_empty() => ids
                        .iter()
                        .map(|id| self.case(at, id.as_str().unwrap_or_default()))
                        .collect::<Result<_, _>>()?,
                    _ => self
                        .cases
                        .list(sandbox, &format!("{}/", at.account))
                        .into_iter()
                        .map(|(_, v)| v)
                        .collect(),
                };
                let items = records
                    .into_iter()
                    .filter(|r| {
                        let case = &r["case"];
                        (body["includeResolvedCases"] == true || case["status"] != "resolved")
                            && body["displayId"]
                                .as_str()
                                .is_none_or(|d| case["displayId"] == d)
                            && within(body, case["timeCreated"].as_str().unwrap_or_default())
                    })
                    .map(|r| {
                        let mut case = r["case"].clone();
                        if body["includeCommunications"] != false {
                            let recent: Vec<Value> = r["communications"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .rev()
                                .take(5)
                                .cloned()
                                .collect();
                            case["recentCommunications"] = json!({ "communications": recent });
                        }
                        case
                    })
                    .collect();
                page(body, items, "cases")?
            }
            "ResolveCase" => {
                let mut record = self.case(at, body["caseId"].as_str().unwrap_or_default())?;
                let before = record["case"]["status"].clone();
                record["case"]["status"] = json!("resolved");
                self.save(at, &record)?;
                json!({ "initialCaseStatus": before, "finalCaseStatus": "resolved" })
            }
            "AddAttachmentsToSet" => {
                let (id, mut record) = match body["attachmentSetId"].as_str() {
                    Some(id) => (id.to_string(), self.set(at, id)?),
                    None => (
                        self.host.ids.uuid().to_string(),
                        json!({ "expires": now.unix_timestamp() + 3600, "ids": [] }),
                    ),
                };
                let files = body["attachments"]
                    .as_array()
                    .filter(|a| !a.is_empty())
                    .ok_or_else(|| invalid("attachments is required"))?;
                let mut ids = record["ids"].as_array().cloned().unwrap_or_default();
                if ids.len() + files.len() > 3 {
                    return Err(fail(
                        "AttachmentLimitExceeded",
                        "a set holds at most 3 attachments",
                    ));
                }
                let mut added = Vec::new();
                for file in files {
                    let data = file["data"].as_str().unwrap_or_default();
                    let size = B64
                        .decode(data)
                        .map_err(|_| invalid("data is not base64"))?
                        .len();
                    if size > 5 << 20 {
                        return Err(fail(
                            "AttachmentSetSizeLimitExceeded",
                            "an attachment is at most 5 MB",
                        ));
                    }
                    let name = file["fileName"]
                        .as_str()
                        .filter(|n| !n.is_empty())
                        .ok_or_else(|| invalid("fileName is required"))?;
                    added.push(json!({ "fileName": name, "data": data }));
                }
                for file in added {
                    let attachment = format!("attachment-{}", self.host.ids.uuid());
                    self.attachments.put(sandbox, &at.key(&attachment), &file)?;
                    ids.push(json!(attachment));
                }
                record["ids"] = json!(ids);
                self.sets.put(sandbox, &at.key(&id), &record)?;
                let expires = record["expires"]
                    .as_i64()
                    .and_then(|s| time::OffsetDateTime::from_unix_timestamp(s).ok())
                    .and_then(|t| t.format(&Rfc3339).ok());
                json!({ "attachmentSetId": id, "expiryTime": expires })
            }
            "DescribeAttachment" => {
                let id = body["attachmentId"].as_str().unwrap_or_default();
                let attachment = self
                    .attachments
                    .get(sandbox, &at.key(id))
                    .ok_or_else(|| fail("AttachmentIdNotFound", format!("No attachment {id}")))?;
                json!({ "attachment": attachment })
            }
            _ => return Err(CloudError::not_implemented(&at.ctx.service, &at.ctx.op)),
        })
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Support {
    fn manifest(&self) -> &'static ServiceManifest {
        &gen::MANIFEST
    }

    fn routes(&self) -> &'static RouteTable {
        &gen::ROUTES
    }

    fn ops(&self) -> &'static [OpMeta] {
        &gen::OPS
    }

    async fn dispatch(
        &self,
        ctx: &RequestContext,
        op: OpId,
        input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        let account = match &ctx.scope {
            Scope::Aws { account, .. } => account.clone(),
            _ => "000000000000".into(),
        };
        let at = At { ctx, account };
        let _held = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        self.run(&at, meta.name, &input.body).map(OpOutput::json)
    }
}
