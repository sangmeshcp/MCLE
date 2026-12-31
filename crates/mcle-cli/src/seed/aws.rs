use super::{fields, named, or_empty, text, Object, Secret, Seeder};
use anyhow::{Context, Result};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields, default)]
pub struct Seed {
    region: Option<String>,
    #[serde(deserialize_with = "named")]
    buckets: Vec<Bucket>,
    #[serde(deserialize_with = "or_empty")]
    secrets: Vec<Secret>,
    #[serde(deserialize_with = "or_empty")]
    parameters: Vec<Parameter>,
    #[serde(deserialize_with = "named")]
    queues: Vec<Name>,
    #[serde(deserialize_with = "named")]
    topics: Vec<Name>,
    #[serde(deserialize_with = "or_empty")]
    policies: Vec<Policy>,
    #[serde(deserialize_with = "or_empty")]
    roles: Vec<Role>,
    #[serde(deserialize_with = "named")]
    users: Vec<User>,
    #[serde(deserialize_with = "or_empty")]
    functions: Vec<Function>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Name {
    name: String,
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
struct Parameter {
    name: String,
    #[serde(deserialize_with = "text")]
    value: String,
    #[serde(rename = "type", default = "string_type")]
    kind: String,
}

fn string_type() -> String {
    "String".into()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    name: String,
    document: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Role {
    name: String,
    /// The service that may assume the role, unless `trust` says who may.
    #[serde(default = "lambda_service")]
    service: String,
    trust: Option<Value>,
    /// Managed policies: names from `policies`, or ARNs.
    #[serde(default, deserialize_with = "or_empty")]
    policies: Vec<String>,
    /// An inline policy document.
    policy: Option<Value>,
}

fn lambda_service() -> String {
    "lambda.amazonaws.com".into()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct User {
    name: String,
    #[serde(default, deserialize_with = "or_empty")]
    policies: Vec<String>,
    policy: Option<Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Function {
    name: String,
    runtime: String,
    handler: String,
    code: String,
    /// A role name or ARN.
    #[serde(default = "default_role")]
    role: String,
    #[serde(default, deserialize_with = "fields")]
    environment: BTreeMap<String, String>,
    timeout: Option<u32>,
    memory: Option<u32>,
}

fn default_role() -> String {
    "mcle-seed".into()
}

struct Aws<'a> {
    s: &'a Seeder<'a>,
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
        let aws = Aws {
            s,
            region: self.region.clone().unwrap_or_else(|| "us-east-1".into()),
        };
        for b in &self.buckets {
            aws.bucket(b).await?;
        }
        for x in &self.secrets {
            let body = json!({"Name": x.name, "SecretString": x.value});
            aws.target(
                "secret",
                &x.name,
                "secretsmanager",
                "secretsmanager.CreateSecret",
                body,
            )
            .await?;
        }
        for p in &self.parameters {
            let body = json!({"Name": p.name, "Value": p.value, "Type": p.kind, "Overwrite": true});
            aws.target("parameter", &p.name, "ssm", "AmazonSSM.PutParameter", body)
                .await?;
        }
        for q in &self.queues {
            let body = json!({"QueueName": q.name});
            aws.target("queue", &q.name, "sqs", "AmazonSQS.CreateQueue", body)
                .await?;
        }
        for t in &self.topics {
            aws.query(
                "topic",
                "sns",
                "2010-03-31",
                "CreateTopic",
                &[("Name", &t.name)],
            )
            .await?;
        }
        if self.policies.is_empty()
            && self.roles.is_empty()
            && self.users.is_empty()
            && self.functions.is_empty()
        {
            return Ok(());
        }
        let account = aws.account().await?;
        for p in &self.policies {
            let doc = p.document.to_string();
            aws.iam(
                "CreatePolicy",
                &[("PolicyName", &p.name), ("PolicyDocument", &doc)],
            )
            .await?;
        }
        for r in &self.roles {
            let trust = r.trust.clone().unwrap_or_else(|| {
                json!({"Version": "2012-10-17", "Statement": [{"Effect": "Allow",
                       "Principal": {"Service": r.service}, "Action": "sts:AssumeRole"}]})
            });
            aws.iam(
                "CreateRole",
                &[
                    ("RoleName", &r.name),
                    ("AssumeRolePolicyDocument", &trust.to_string()),
                ],
            )
            .await?;
            aws.grant("Role", &r.name, &r.policies, r.policy.as_ref(), &account)
                .await?;
        }
        for u in &self.users {
            aws.iam("CreateUser", &[("UserName", &u.name)]).await?;
            aws.grant("User", &u.name, &u.policies, u.policy.as_ref(), &account)
                .await?;
        }
        for f in &self.functions {
            aws.function(f, &account).await?;
        }
        Ok(())
    }
}

impl Aws<'_> {
    fn auth(&self, service: &str) -> String {
        format!(
            "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20260101/{}/{service}/aws4_request, \
             SignedHeaders=host, Signature=mcle",
            self.region
        )
    }

    async fn bucket(&self, b: &Bucket) -> Result<()> {
        let mut call = self
            .s
            .call(
                format!("aws bucket `{}`", b.name),
                "PUT",
                format!("/{}", b.name),
            )
            .header("authorization", &self.auth("s3"));
        if self.region != "us-east-1" {
            call = call.bytes(
                "application/xml",
                format!(
                    "<CreateBucketConfiguration><LocationConstraint>{}</LocationConstraint></CreateBucketConfiguration>",
                    self.region
                )
                .into_bytes(),
            );
        }
        call.send().await?;
        for o in &b.objects {
            self.s
                .call(
                    format!("aws object `{}/{}`", b.name, o.key),
                    "PUT",
                    format!("/{}/{}", b.name, super::encode_key(&o.key)),
                )
                .header("authorization", &self.auth("s3"))
                .bytes("application/octet-stream", o.data(&self.s.files)?)
                .send()
                .await?;
        }
        Ok(())
    }

    async fn target(
        &self,
        kind: &str,
        name: &str,
        service: &str,
        target: &str,
        body: Value,
    ) -> Result<()> {
        let version = if service == "sqs" { "1.0" } else { "1.1" };
        self.s
            .call(format!("aws {kind} `{name}`"), "POST", "/".into())
            .header("authorization", &self.auth(service))
            .header("x-amz-target", target)
            .bytes(
                &format!("application/x-amz-json-{version}"),
                body.to_string().into_bytes(),
            )
            .send()
            .await
            .map(drop)
    }

    async fn query(
        &self,
        what: &str,
        service: &str,
        version: &str,
        action: &str,
        params: &[(&str, &str)],
    ) -> Result<String> {
        let mut form = format!("Action={action}&Version={version}");
        for (k, v) in params {
            form.push_str(&format!("&{k}={}", super::encode(v)));
        }
        let name = params.first().map_or("", |(_, v)| v);
        let reply = self
            .s
            .call(format!("aws {what} `{name}`"), "POST", "/".into())
            .header("authorization", &self.auth(service))
            .bytes("application/x-www-form-urlencoded", form.into_bytes())
            .send()
            .await?;
        Ok(reply.text)
    }

    async fn iam(&self, action: &str, params: &[(&str, &str)]) -> Result<()> {
        self.query(
            &format!("iam {action}"),
            "iam",
            "2010-05-08",
            action,
            params,
        )
        .await
        .map(drop)
    }

    async fn account(&self) -> Result<String> {
        let xml = self
            .query("account", "sts", "2011-06-15", "GetCallerIdentity", &[])
            .await?;
        xml.split_once("<Account>")
            .and_then(|(_, rest)| rest.split_once("</Account>"))
            .map(|(id, _)| id.to_string())
            .context("the aws account is unknown")
    }

    /// Attaches managed and inline policies to a role or user.
    async fn grant(
        &self,
        kind: &str,
        name: &str,
        policies: &[String],
        inline: Option<&Value>,
        account: &str,
    ) -> Result<()> {
        let member = format!("{kind}Name");
        for p in policies {
            let arn = if p.starts_with("arn:") {
                p.clone()
            } else {
                format!("arn:aws:iam::{account}:policy/{p}")
            };
            self.iam(
                &format!("Attach{kind}Policy"),
                &[(&member, name), ("PolicyArn", &arn)],
            )
            .await?;
        }
        if let Some(doc) = inline {
            self.iam(
                &format!("Put{kind}Policy"),
                &[
                    (&member, name),
                    ("PolicyName", "seed"),
                    ("PolicyDocument", &doc.to_string()),
                ],
            )
            .await?;
        }
        Ok(())
    }

    async fn function(&self, f: &Function, account: &str) -> Result<()> {
        let role = if f.role.starts_with("arn:") {
            f.role.clone()
        } else {
            format!("arn:aws:iam::{account}:role/{}", f.role)
        };
        let mut body = json!({
            "FunctionName": f.name, "Runtime": f.runtime, "Handler": f.handler, "Role": role,
            "Code": {"ZipFile": B64.encode(self.s.files.code(&f.code)?)},
            "Environment": {"Variables": f.environment},
        });
        if let Some(t) = f.timeout {
            body["Timeout"] = json!(t);
        }
        if let Some(m) = f.memory {
            body["MemorySize"] = json!(m);
        }
        self.s
            .call(
                format!("aws function `{}`", f.name),
                "POST",
                "/2015-03-31/functions".into(),
            )
            .header("authorization", &self.auth("lambda"))
            .json(&body)
            .send()
            .await
            .map(drop)
    }
}
