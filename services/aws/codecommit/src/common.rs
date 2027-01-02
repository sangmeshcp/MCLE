//! Errors, request members, pagination and the stored records.

use crate::git::{Entry, Files};
use mcle_sdk::{CloudError, Host, RequestContext, Scope, Store};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;

pub type R<T> = Result<T, CloudError>;

pub fn fail(code: &str, message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code(code)
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Repo {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub default_branch: Option<String>,
    pub created: f64,
    pub modified: f64,
    #[serde(default)]
    pub tags: BTreeMap<String, String>,
    #[serde(default)]
    pub triggers: Vec<Value>,
    #[serde(default)]
    pub triggers_id: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Commit {
    pub id: String,
    pub tree: String,
    pub parents: Vec<String>,
    pub message: String,
    pub author: String,
    pub email: String,
    pub date: i64,
    pub files: Files,
}

impl Commit {
    pub fn json(&self) -> Value {
        let who = json!({
            "name": self.author,
            "email": self.email,
            "date": format!("{} +0000", self.date),
        });
        json!({
            "commitId": self.id,
            "treeId": self.tree,
            "parents": self.parents,
            "message": self.message,
            "author": who,
            "committer": who,
            "additionalData": "",
        })
    }
}

pub fn required<'a>(body: &'a Value, member: &str, code: &str) -> R<&'a str> {
    body[member]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| fail(code, format!("{member} is required")))
}

pub fn text<'a>(body: &'a Value, member: &str) -> Option<&'a str> {
    body[member].as_str()
}

/// A page of `items` from the offset token, and the next token.
pub fn page<T>(items: Vec<T>, body: &Value, max_member: &str, most: usize) -> R<(Vec<T>, Value)> {
    let from = match body.get("nextToken").or_else(|| body.get("NextToken")) {
        None | Some(Value::Null) => 0,
        Some(v) => v
            .as_str()
            .and_then(|s| s.parse::<usize>().ok())
            .filter(|n| *n <= items.len())
            .ok_or_else(|| fail("InvalidContinuationTokenException", "Invalid token"))?,
    };
    let size = match body.get(max_member) {
        None | Some(Value::Null) => most,
        Some(v) => v
            .as_u64()
            .filter(|n| *n >= 1)
            .map(|n| (n as usize).min(most))
            .ok_or_else(|| fail("InvalidMaxResultsException", "Invalid maximum results"))?,
    };
    let total = items.len();
    let out: Vec<T> = items.into_iter().skip(from).take(size).collect();
    let next = from + out.len();
    let token = if next < total {
        json!(next.to_string())
    } else {
        Value::Null
    };
    Ok((out, token))
}

/// Adds `member` only when there is a value.
pub fn with(mut out: Value, member: &str, value: Value) -> Value {
    if !value.is_null() {
        out[member] = value;
    }
    out
}

pub struct Stores {
    pub host: Host,
    pub repos: Store<Repo>,
    pub branches: Store<String>,
    pub commits: Store<Commit>,
    pub blobs: Store<String>,
    pub pulls: Store<Value>,
    pub comments: Store<Value>,
    /// Trigger deliveries the current request owes.
    pub owed: std::sync::Mutex<Vec<crate::triggers::Delivery>>,
}

impl Stores {
    pub fn new(host: &Host) -> Self {
        let s = host.state.clone();
        Stores {
            host: host.clone(),
            repos: Store::new(s.clone(), "codecommit-repos"),
            branches: Store::new(s.clone(), "codecommit-branches"),
            commits: Store::new(s.clone(), "codecommit-commits"),
            blobs: Store::new(s.clone(), "codecommit-blobs"),
            pulls: Store::new(s.clone(), "codecommit-pulls"),
            comments: Store::new(s, "codecommit-comments"),
            owed: Default::default(),
        }
    }

    pub fn now(&self) -> f64 {
        self.host.clock.now().unix_timestamp_nanos() as f64 / 1e9
    }
}

/// One request's sandbox and region.
pub struct Req<'a> {
    pub ctx: &'a RequestContext,
    pub account: String,
    pub region: String,
}

impl<'a> Req<'a> {
    pub fn new(ctx: &'a RequestContext) -> Self {
        let (account, region) = match &ctx.scope {
            Scope::Aws { account, region } => (account.clone(), region.clone()),
            _ => ("000000000000".into(), "us-east-1".into()),
        };
        Req {
            ctx,
            account,
            region,
        }
    }

    pub fn prefix(&self) -> String {
        format!("{}/{}/", self.account, self.region)
    }

    pub fn arn(&self, repo: &str) -> String {
        format!("arn:aws:codecommit:{}:{}:{repo}", self.region, self.account)
    }

    pub fn caller(&self) -> String {
        let id = &self.ctx.principal.id;
        if id.starts_with("arn:") {
            id.clone()
        } else {
            format!("arn:aws:iam::{}:root", self.account)
        }
    }
}

pub fn entry_json(path: &str, entry: &Entry) -> Value {
    json!({ "blobId": entry.blob, "path": path, "mode": crate::git::mode_bits(&entry.mode) })
}
