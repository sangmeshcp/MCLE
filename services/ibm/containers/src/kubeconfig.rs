//! `applyRBACAndGetKubeconfig`: the administrator's certificate with `admin`, else the caller's
//! IAM token. IBM's OIDC auth provider with token refresh is not emulated.

use crate::{key, Containers};
use base64::Engine as _;
use mcle_engine_compute::{Compute, ComputeEngine};
use mcle_sdk::{Body, CloudError, OpInput, OpOutput, RequestContext};
use serde_json::json;

impl Containers {
    pub(crate) fn kubeconfig(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let cluster = self.cluster(ctx, input.body["cluster"].as_str().unwrap_or_default())?;
        let id = cluster["id"].as_str().unwrap_or_default();
        let name = cluster["name"].as_str().unwrap_or_default();
        if cluster["type"] == "openshift" {
            return Err(CloudError::not_implemented(
                "containers",
                "MCLE runs no OpenShift, so an OpenShift cluster has no kubeconfig",
            ));
        }
        let compute = Compute::of(&self.host);
        if compute.cluster_status(&ctx.sandbox, &key(id)).is_none() {
            return Err(CloudError::not_implemented(
                "containers",
                "a kubeconfig needs a cluster to reach: start MCLE with --sidecars <docker|podman> \
                 --kubernetes",
            ));
        }
        let credentials = compute
            .cluster_credentials(&ctx.sandbox, &key(id))
            .map_err(|e| e.with_code("conflict"))?;
        let admin = input.body["admin"] == true;
        let auth = if admin {
            credentials.certificate_user()
        } else {
            let header = input
                .headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("authorization"));
            let token = header.and_then(|(_, v)| v.strip_prefix("Bearer "));
            json!({"token": token.ok_or_else(|| CloudError::access_denied(
                "A kubeconfig without admin=true carries an IAM bearer token"))?})
        };
        let yaml = credentials.kubeconfig(name, &format!("mcle/{id}"), auth);
        if input.body["format"] == "yaml" {
            return Ok(OpOutput {
                status: 200,
                headers: Vec::new(),
                body: Body::Text {
                    content_type: "application/yaml".into(),
                    data: yaml,
                },
            });
        }
        // The IBM CLI and the Terraform provider unpack a zip and look for a `.yaml` file.
        let pem = |b64: &str| {
            base64::engine::general_purpose::STANDARD
                .decode(b64)
                .unwrap_or_default()
        };
        let (ca, certificate, private) = (
            pem(&credentials.ca),
            pem(&credentials.certificate),
            pem(&credentials.key),
        );
        let file = format!("kube-config-{name}.yaml");
        let mut files: Vec<(&str, &[u8])> = vec![(&file, yaml.as_bytes()), ("ca.pem", &ca)];
        if admin {
            files.push(("admin.pem", &certificate));
            files.push(("admin-key.pem", &private));
        }
        let zip = mcle_runtime::zip::stored(&files);
        Ok(OpOutput {
            status: 200,
            headers: Vec::new(),
            body: Body::Bytes {
                content_type: "application/zip".into(),
                data: zip.into(),
            },
        })
    }
}
