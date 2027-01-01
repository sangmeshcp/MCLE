use super::{encode, fields, named, or_empty, Object, Seeder};
use anyhow::{Context, Result};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields, default)]
pub struct Seed {
    project: Option<String>,
    region: Option<String>,
    #[serde(deserialize_with = "named")]
    buckets: Vec<Bucket>,
    #[serde(deserialize_with = "or_empty")]
    secrets: Vec<super::Secret>,
    #[serde(deserialize_with = "named")]
    topics: Vec<Topic>,
    #[serde(deserialize_with = "or_empty")]
    service_accounts: Vec<String>,
    /// Added to the project's policy.
    #[serde(deserialize_with = "or_empty")]
    iam: Vec<Binding>,
    #[serde(deserialize_with = "or_empty")]
    functions: Vec<Function>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Bucket {
    name: String,
    #[serde(default, deserialize_with = "or_empty")]
    objects: Vec<Object>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Topic {
    name: String,
    #[serde(default, deserialize_with = "or_empty")]
    subscriptions: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Binding {
    role: String,
    /// `user:…` and the like, or the name of a service account of the project.
    members: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Function {
    name: String,
    runtime: String,
    entry_point: String,
    code: String,
    #[serde(default, deserialize_with = "fields")]
    environment: BTreeMap<String, String>,
    /// A Pub/Sub topic that triggers the function, instead of HTTP.
    topic: Option<String>,
}

struct Gcp<'a> {
    s: &'a Seeder<'a>,
    project: String,
    region: String,
}

impl Seed {
    pub fn objects(&self) -> impl Iterator<Item = &Object> {
        self.buckets.iter().flat_map(|b| &b.objects)
    }

    pub fn sources(&self) -> impl Iterator<Item = &str> {
        self.functions.iter().map(|f| f.code.as_str())
    }

    pub async fn apply(&self, s: &Seeder<'_>) -> Result<()> {
        if self.buckets.is_empty()
            && self.secrets.is_empty()
            && self.topics.is_empty()
            && self.service_accounts.is_empty()
            && self.iam.is_empty()
            && self.functions.is_empty()
        {
            return Ok(());
        }
        let gcp = Gcp {
            s,
            project: match &self.project {
                Some(p) => p.clone(),
                None => s.env("gcp", "GOOGLE_CLOUD_PROJECT").await?,
            },
            region: self.region.clone().unwrap_or_else(|| "us-central1".into()),
        };
        for b in &self.buckets {
            gcp.bucket(b).await?;
        }
        for x in &self.secrets {
            let secrets = format!("/v1/projects/{}/secrets", gcp.project);
            gcp.call(
                "POST",
                "secretmanager",
                format!("{secrets}?secretId={}", encode(&x.name)),
                json!({"replication": {"automatic": {}}}),
            )
            .await?;
            gcp.call(
                "POST",
                "secretmanager",
                format!("{secrets}/{}:addVersion", x.name),
                json!({"payload": {"data": B64.encode(&x.value)}}),
            )
            .await?;
        }
        for t in &self.topics {
            let topic = gcp.topic(&t.name);
            gcp.call("PUT", "pubsub", format!("/v1/{topic}"), json!({}))
                .await?;
            for x in &t.subscriptions {
                let path = format!("/v1/projects/{}/subscriptions/{x}", gcp.project);
                gcp.call("PUT", "pubsub", path, json!({"topic": topic}))
                    .await?;
            }
        }
        for a in &self.service_accounts {
            let path = format!("/v1/projects/{}/serviceAccounts", gcp.project);
            gcp.call("POST", "iam", path, json!({"accountId": a}))
                .await?;
        }
        for f in &self.functions {
            gcp.function(f).await?;
        }
        if !self.iam.is_empty() {
            gcp.bind(&self.iam).await?;
        }
        Ok(())
    }
}

impl Gcp<'_> {
    async fn call(&self, method: &str, api: &str, path: String, body: Value) -> Result<Value> {
        self.s
            .call(format!("gcp {api} `{path}`"), method, path)
            .host(&format!("{api}.googleapis.com"))
            .json(&body)
            .send()
            .await
            .map(|r| r.json())
    }

    fn topic(&self, name: &str) -> String {
        format!("projects/{}/topics/{name}", self.project)
    }

    async fn bucket(&self, b: &Bucket) -> Result<()> {
        let path = format!("/storage/v1/b?project={}", encode(&self.project));
        self.call("POST", "storage", path, json!({"name": b.name}))
            .await?;
        for o in &b.objects {
            self.s
                .call(
                    format!("gcp object `{}/{}`", b.name, o.key),
                    "POST",
                    format!(
                        "/upload/storage/v1/b/{}/o?uploadType=media&name={}",
                        b.name,
                        encode(&o.key)
                    ),
                )
                .host("storage.googleapis.com")
                .bytes("application/octet-stream", o.data(&self.s.files)?)
                .send()
                .await?;
        }
        Ok(())
    }

    async fn function(&self, f: &Function) -> Result<()> {
        let api = "cloudfunctions";
        let functions = format!(
            "/v2/projects/{}/locations/{}/functions",
            self.project, self.region
        );
        let upload = self
            .call(
                "POST",
                api,
                format!("{functions}:generateUploadUrl"),
                json!({}),
            )
            .await?;
        let token = upload["uploadUrl"]
            .as_str()
            .and_then(|u| u.split_once('?'))
            .context("no upload URL for the function's code")?
            .1;
        self.s
            .call(
                format!("gcp function code `{}`", f.name),
                "PUT",
                format!("{functions}:uploadSource?{token}"),
            )
            .host("cloudfunctions.googleapis.com")
            .bytes("application/zip", self.s.files.code(&f.code)?)
            .send()
            .await?;
        let mut body = json!({
            "buildConfig": {"runtime": f.runtime, "entryPoint": f.entry_point,
                            "source": {"storageSource": upload["storageSource"]}},
            "serviceConfig": {"environmentVariables": f.environment},
        });
        if let Some(t) = &f.topic {
            body["eventTrigger"] = json!({
                "eventType": "google.cloud.pubsub.topic.v1.messagePublished",
                "pubsubTopic": self.topic(t)});
        }
        let path = format!("{functions}?functionId={}", f.name);
        self.call("POST", api, path, body).await.map(drop)
    }

    async fn bind(&self, bindings: &[Binding]) -> Result<()> {
        let project = format!("/v1/projects/{}", self.project);
        let api = "cloudresourcemanager";
        // An older version would drop the conditions of the bindings already there.
        let read = json!({"options": {"requestedPolicyVersion": 3}});
        let mut policy = self
            .call("POST", api, format!("{project}:getIamPolicy"), read)
            .await?;
        let mut all = policy["bindings"].as_array().cloned().unwrap_or_default();
        for b in bindings {
            let members: Vec<String> = (b.members.iter())
                .map(|m| {
                    if m.contains(':') || m == "allUsers" || m == "allAuthenticatedUsers" {
                        m.clone()
                    } else {
                        format!(
                            "serviceAccount:{m}@{}.iam.gserviceaccount.com",
                            self.project
                        )
                    }
                })
                .collect();
            all.push(json!({"role": b.role, "members": members}));
        }
        policy["bindings"] = json!(all);
        let path = format!("{project}:setIamPolicy");
        self.call("POST", api, path, json!({"policy": policy}))
            .await
            .map(drop)
    }
}
