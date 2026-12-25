//! Real clusters with `--kubernetes`: what DescribeCluster reports of them, and how the bearer
//! tokens of `aws eks get-token` are judged.

use crate::{account_region, parent, Eks, CLUSTER};
use base64::Engine as _;
use mcle_engine_compute::cluster::{ClusterOwner, ClusterPhase, Gateway};
use mcle_engine_compute::{Compute, ComputeEngine};
use mcle_engine_crud::CrudEngine;
use mcle_sdk::{Host, RequestContext, SandboxId};
use serde_json::{json, Value};
use std::sync::Arc;

const PREFIX: &str = "aws|";
/// EKS accepts a token for this long after it was signed.
const TOKEN_SECONDS: i64 = 15 * 60;

struct Owner {
    host: Host,
    sandbox: SandboxId,
    /// `account/region`.
    parent: String,
    name: String,
}

#[async_trait::async_trait]
impl ClusterOwner for Owner {
    fn exists(&self) -> bool {
        let id = format!("{}/{}", self.parent, self.name);
        let engine = CrudEngine::new(&self.host);
        engine.get(&self.sandbox, CLUSTER, &id).is_some()
    }

    /// The token is a presigned `GetCallerIdentity` URL. Signatures are not verified, as
    /// nowhere in MCLE; its access key is then asked to describe the cluster.
    async fn authenticate(&self, gateway: Gateway, token: &str) -> Option<String> {
        let url = token.strip_prefix("k8s-aws-v1.")?;
        let url = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(url.trim_end_matches('='))
            .ok()?;
        let url = String::from_utf8(url).ok()?;
        let query = mcle_sdk::util::parse_query(url.split_once('?')?.1);
        let get = |k: &str| {
            let found = query.iter().find(|(n, _)| n == k);
            found.map(|(_, v)| v.as_str())
        };
        let signed = get("X-Amz-SignedHeaders")?;
        if get("Action") != Some("GetCallerIdentity")
            || !signed.split(';').any(|h| h == "x-k8s-aws-id")
        {
            return None;
        }
        let date = get("X-Amz-Date")?;
        let format =
            time::macros::format_description!("[year][month][day]T[hour][minute][second]Z");
        let at = time::PrimitiveDateTime::parse(date, &format).ok()?;
        let age = time::OffsetDateTime::now_utc() - at.assume_utc();
        if !(-TOKEN_SECONDS..=TOKEN_SECONDS).contains(&age.whole_seconds()) {
            return None;
        }
        let key = get("X-Amz-Credential")?.split('/').next()?;
        if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric()) {
            return None;
        }
        let region = self.parent.split('/').nth(1)?;
        let auth = format!(
            "AWS4-HMAC-SHA256 Credential={key}/{}/{region}/eks/aws4_request, \
             SignedHeaders=host, Signature=0",
            date.get(..8)?
        );
        let mut headers = vec![
            ("authorization", auth.as_str()),
            ("x-amz-date", date),
            ("x-mcle-sandbox", self.sandbox.0.as_str()),
        ];
        if let Some(session) = get("X-Amz-Security-Token") {
            headers.push(("x-amz-security-token", session));
        }
        let status = gateway
            .status(
                "GET",
                &format!("eks.{region}.amazonaws.com"),
                &format!("/clusters/{}", self.name),
                &headers,
                "",
            )
            .await?;
        (status == 200).then(|| format!("mcle:{key}"))
    }
}

fn key(parent: &str, name: &str) -> String {
    format!("{PREFIX}{parent}/{name}")
}

fn start(host: &Host, sandbox: &SandboxId, parent: &str, name: &str) {
    let owner = Arc::new(Owner {
        host: host.clone(),
        sandbox: sandbox.clone(),
        parent: parent.into(),
        name: name.into(),
    });
    let data = json!({"parent": parent, "name": name});
    Compute::of(host).create_cluster(sandbox, &key(parent, name), data, owner);
}

impl Eks {
    pub(crate) fn start_cluster(&self, ctx: &RequestContext, name: &str) {
        start(&self.host, &ctx.sandbox, &parent(ctx), name);
    }

    pub(crate) fn stop_cluster(&self, ctx: &RequestContext, name: &str) {
        Compute::of(&self.host).delete_cluster(&ctx.sandbox, &key(&parent(ctx), name));
    }

    /// The cluster as DescribeCluster answers it while MCLE runs one for it.
    pub(crate) fn observed(&self, ctx: &RequestContext, name: &str, mut body: Value) -> Value {
        let (account, region) = account_region(ctx);
        let key = key(&format!("{account}/{region}"), name);
        let Some(status) = Compute::of(&self.host).cluster_status(&ctx.sandbox, &key) else {
            return body;
        };
        if let Some(o) = body.as_object_mut() {
            o.remove("endpoint");
        }
        body["certificateAuthority"] = json!({});
        match status.phase {
            ClusterPhase::Creating => body["status"] = json!("CREATING"),
            ClusterPhase::Ready => {
                body["status"] = json!("ACTIVE");
                body["endpoint"] = json!(format!("https://{}", status.endpoint));
                body["certificateAuthority"] = json!({"data": status.ca});
            }
            ClusterPhase::Failed(why) => {
                body["status"] = json!("FAILED");
                body["health"] = json!({"issues": [
                    {"code": "InternalFailure", "message": why, "resourceIds": [name]}]});
            }
        }
        body
    }

    pub(crate) fn resume_clusters(&self, sandboxes: &[SandboxId]) {
        let compute = Compute::of(&self.host);
        if !compute.kubernetes() {
            return;
        }
        for sb in sandboxes {
            for (_, data) in compute.desired_clusters(sb, PREFIX) {
                if let (Some(parent), Some(name)) = (data["parent"].as_str(), data["name"].as_str())
                {
                    start(&self.host, sb, parent, name);
                }
            }
        }
    }
}
