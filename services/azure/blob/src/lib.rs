#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use base64::Engine as _;
use mcle_engine_crud::{CrudEngine, GenericCrudFacade, NoShaper};
use mcle_sdk::crud::{CrudRecord, CrudTarget};
use mcle_sdk::{
    Body, CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext,
    RouteTable, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Map, Value};
use std::sync::Arc;
use time::format_description::well_known::Rfc2822;

const BLOB: &str = "blob";
/// Record type the `storage` service keeps blob containers under (`storageAccounts/…/containers/…`).
const CONTAINER: &str = "container";
/// Record type the `storage` service keeps accounts under.
const ACCOUNT: &str = "account";
const SERVICE: &str = "blob_service";
const DEFAULT_PROPERTIES: &str = "<?xml version=\"1.0\" encoding=\"utf-8\"?><StorageServiceProperties><Logging><Version>1.0</Version><Read>false</Read><Write>false</Write><Delete>false</Delete><RetentionPolicy><Enabled>false</Enabled></RetentionPolicy></Logging><HourMetrics><Version>1.0</Version><Enabled>true</Enabled><IncludeAPIs>true</IncludeAPIs><RetentionPolicy><Enabled>true</Enabled><Days>7</Days></RetentionPolicy></HourMetrics><MinuteMetrics><Version>1.0</Version><Enabled>false</Enabled><RetentionPolicy><Enabled>false</Enabled></RetentionPolicy></MinuteMetrics><Cors /><DeleteRetentionPolicy><Enabled>false</Enabled></DeleteRetentionPolicy><StaticWebsite><Enabled>false</Enabled></StaticWebsite></StorageServiceProperties>";
const VERSION: &str = "2025-11-05";
/// Content headers a blob keeps, as set on upload (`x-ms-blob-<name>`) and returned (`<name>`).
const CONTENT: [&str; 5] = [
    "content-type",
    "content-encoding",
    "content-language",
    "content-disposition",
    "cache-control",
];

/// Blob storage on `<account>.blob.core.windows.net`. Containers are the ones the `storage`
/// service manages; blobs keep their bytes, content headers, metadata and access tier.
pub struct Blob {
    generic: GenericCrudFacade,
    host: Host,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let _ = adapter;
    Arc::new(Blob {
        generic: GenericCrudFacade::new(
            host,
            &gen::MANIFEST,
            &gen::ROUTES,
            &gen::OPS,
            &gen::CRUD_RESOURCES,
            Arc::new(NoShaper),
        ),
        host: host.clone(),
    })
}

fn header<'a>(input: &'a OpInput, name: &str) -> Option<&'a str> {
    input
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

fn metadata(input: &OpInput) -> Map<String, Value> {
    input
        .headers
        .iter()
        .filter_map(|(k, v)| {
            let k = k.to_ascii_lowercase();
            k.strip_prefix("x-ms-meta-")
                .map(|n| (n.to_string(), json!(v)))
        })
        .collect()
}

/// A storage error: XML body (none for HEAD), code also in `x-ms-error-code`.
fn error(method: &str, status: u16, code: &str, message: &str) -> OpOutput {
    let mut out = if method == "HEAD" {
        OpOutput::empty(status)
    } else {
        let mut o = OpOutput::empty(status);
        o.body = Body::Text {
            content_type: "application/xml".into(),
            data: format!(
                "<?xml version=\"1.0\" encoding=\"utf-8\"?><Error><Code>{code}</Code><Message>{message}</Message></Error>"
            ),
        };
        o
    };
    out.headers.push(("x-ms-error-code".into(), code.into()));
    out
}

impl Blob {
    fn engine(&self) -> &CrudEngine {
        self.generic.engine()
    }

    fn now(&self) -> (i64, String) {
        let t = self.host.clock.now();
        (
            t.unix_timestamp(),
            t.format(&Rfc2822)
                .unwrap_or_default()
                .replace("+0000", "GMT"),
        )
    }

    fn container_exists(&self, ctx: &RequestContext, account: &str, container: &str) -> bool {
        let suffix = format!(
            "/storageaccounts/{}/blobservices/default/containers/{}",
            account.to_ascii_lowercase(),
            container.to_ascii_lowercase()
        );
        self.engine()
            .list(&ctx.sandbox, CONTAINER, "/")
            .iter()
            .any(|r| r.id.ends_with(&suffix))
    }

    fn account_exists(&self, ctx: &RequestContext, account: &str) -> bool {
        let suffix = format!("/storageaccounts/{}", account.to_ascii_lowercase());
        self.engine()
            .list(&ctx.sandbox, ACCOUNT, "/")
            .iter()
            .any(|r| r.id.ends_with(&suffix))
    }

    /// `Service_GetProperties` and `Service_SetProperties`. Set replaces the stored document.
    fn service_properties(
        &self,
        ctx: &RequestContext,
        account: &str,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let method = input.method.as_str();
        if !self.account_exists(ctx, account) {
            return Ok(error(
                method,
                404,
                "ResourceNotFound",
                "The specified resource does not exist.",
            ));
        }
        let engine = self.engine();
        let sb = &ctx.sandbox;
        let id = format!("blobservice:{}", account.to_ascii_lowercase());
        let current = engine.get(sb, SERVICE, &id);
        let mut out = if op == "Service_SetProperties" {
            let xml = String::from_utf8_lossy(&input.raw).into_owned();
            if !xml.contains("<StorageServiceProperties") {
                return Ok(error(
                    method,
                    400,
                    "InvalidXmlDocument",
                    "XML specified is not syntactically valid.",
                ));
            }
            let body = json!({ "xml": xml });
            match current {
                Some(r) => {
                    engine.replace(sb, r, body)?;
                }
                None => {
                    let t = CrudTarget {
                        id,
                        name: account.to_string(),
                        parent: "/".into(),
                    };
                    engine.create(sb, SERVICE, &t, body)?;
                }
            }
            OpOutput::empty(202)
        } else {
            let xml = current
                .as_ref()
                .and_then(|r| r.body["xml"].as_str())
                .unwrap_or(DEFAULT_PROPERTIES)
                .to_string();
            let mut o = OpOutput::empty(200);
            o.body = Body::Text {
                content_type: "application/xml".into(),
                data: xml,
            };
            o
        };
        out.headers.push(("x-ms-version".into(), VERSION.into()));
        Ok(out)
    }

    fn record_id(account: &str, container: &str, name: &str) -> String {
        format!(
            "blob:{}/{}/{name}",
            account.to_ascii_lowercase(),
            container.to_ascii_lowercase()
        )
    }

    fn headers(&self, b: &Value) -> Vec<(String, String)> {
        let mut h = vec![
            (
                "etag".into(),
                b["etag"].as_str().unwrap_or_default().to_string(),
            ),
            (
                "last-modified".into(),
                b["lastModified"].as_str().unwrap_or_default().to_string(),
            ),
            (
                "x-ms-creation-time".into(),
                b["created"].as_str().unwrap_or_default().to_string(),
            ),
            (
                "x-ms-blob-type".into(),
                b["type"].as_str().unwrap_or("BlockBlob").to_string(),
            ),
            ("x-ms-lease-state".into(), "available".into()),
            ("x-ms-lease-status".into(), "unlocked".into()),
            ("x-ms-server-encrypted".into(), "true".into()),
            ("x-ms-version".into(), VERSION.into()),
            ("accept-ranges".into(), "bytes".into()),
        ];
        if let Some(md5) = b["md5"].as_str().filter(|m| !m.is_empty()) {
            h.push(("content-md5".into(), md5.into()));
        }
        match b["tier"].as_str() {
            Some(t) => h.push(("x-ms-access-tier".into(), t.into())),
            None => {
                h.push(("x-ms-access-tier".into(), "Hot".into()));
                h.push(("x-ms-access-tier-inferred".into(), "true".into()));
            }
        }
        for name in CONTENT {
            if let Some(v) = b["content"][name].as_str() {
                h.push((name.into(), v.into()));
            }
        }
        for (k, v) in b["metadata"].as_object().into_iter().flatten() {
            h.push((
                format!("x-ms-meta-{k}"),
                v.as_str().unwrap_or_default().into(),
            ));
        }
        h
    }

    fn touch(&self, body: &mut Value) {
        let (_, http) = self.now();
        body["lastModified"] = json!(http);
        body["etag"] = json!(format!(
            "\"0x{}\"",
            self.host.ids.hex(15).to_ascii_uppercase()
        ));
    }

    fn upload(
        &self,
        ctx: &RequestContext,
        id: &str,
        name: &str,
        parent: String,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let engine = self.engine();
        let sb = &ctx.sandbox;
        let blob_type = header(input, "x-ms-blob-type").unwrap_or("BlockBlob");
        let data = input.raw.to_vec();
        let md5 = base64::engine::general_purpose::STANDARD.encode(md5(&data));
        let mut content = Map::new();
        for n in CONTENT {
            if let Some(v) = header(input, &format!("x-ms-blob-{n}")) {
                content.insert(n.into(), json!(v));
            }
        }
        if !content.contains_key("content-type") {
            content.insert("content-type".into(), json!("application/octet-stream"));
        }
        let (_, http) = self.now();
        let previous = engine.get(sb, BLOB, id);
        let mut body = json!({
            "name": name,
            "type": blob_type,
            "data": base64::engine::general_purpose::STANDARD.encode(&data),
            "md5": md5,
            "content": content,
            "metadata": metadata(input),
            "created": previous.as_ref().map(|p| p.body["created"].clone()).unwrap_or(json!(http)),
        });
        if let Some(t) = header(input, "x-ms-access-tier") {
            body["tier"] = json!(t);
        }
        self.touch(&mut body);
        match previous {
            Some(r) => {
                engine.replace(sb, r, body.clone())?;
            }
            None => {
                let t = CrudTarget {
                    id: id.to_string(),
                    name: name.to_string(),
                    parent,
                };
                engine.create(sb, BLOB, &t, body.clone())?;
            }
        }
        let mut out = OpOutput::empty(201);
        out.headers = vec![
            (
                "etag".into(),
                body["etag"].as_str().unwrap_or_default().into(),
            ),
            (
                "last-modified".into(),
                body["lastModified"].as_str().unwrap_or_default().into(),
            ),
            (
                "content-md5".into(),
                body["md5"].as_str().unwrap_or_default().into(),
            ),
            ("x-ms-request-server-encrypted".into(), "true".into()),
            ("x-ms-version".into(), VERSION.into()),
        ];
        Ok(out)
    }

    fn update(
        &self,
        ctx: &RequestContext,
        rec: CrudRecord,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let mut body = rec.body.clone();
        match op {
            "Blob_SetMetadata" => body["metadata"] = Value::Object(metadata(input)),
            "Blob_SetHTTPHeaders" => {
                let mut content = Map::new();
                for n in CONTENT {
                    if let Some(v) = header(input, &format!("x-ms-blob-{n}")) {
                        content.insert(n.into(), json!(v));
                    }
                }
                body["content"] = Value::Object(content);
                body["md5"] = json!(header(input, "x-ms-blob-content-md5").unwrap_or_default());
            }
            _ => {
                let tier = header(input, "x-ms-access-tier").unwrap_or("Hot");
                if !matches!(tier, "Hot" | "Cool" | "Cold" | "Archive") {
                    return Ok(error(
                        &input.method,
                        400,
                        "InvalidHeaderValue",
                        "The value for one of the HTTP headers is not in the correct format.",
                    ));
                }
                body["tier"] = json!(tier);
            }
        }
        if op != "Blob_SetTier" {
            self.touch(&mut body);
        }
        let body = self.engine().replace(&ctx.sandbox, rec, body)?.body;
        let mut out = OpOutput::empty(200);
        if op != "Blob_SetTier" {
            out.headers = vec![
                (
                    "etag".into(),
                    body["etag"].as_str().unwrap_or_default().into(),
                ),
                (
                    "last-modified".into(),
                    body["lastModified"].as_str().unwrap_or_default().into(),
                ),
            ];
        }
        out.headers.push(("x-ms-version".into(), VERSION.into()));
        Ok(out)
    }

    fn handle(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let host = header(input, "host").unwrap_or_default();
        let account = host.split('.').next().unwrap_or_default().to_string();
        let container = input.param("containerName").unwrap_or_default().to_string();
        let name = input.param("blob").unwrap_or_default().to_string();
        let method = input.method.as_str();
        if matches!(op, "Service_GetProperties" | "Service_SetProperties") {
            return self.service_properties(ctx, &account, op, input);
        }
        if !self.container_exists(ctx, &account, &container) {
            return Ok(error(
                method,
                404,
                "ContainerNotFound",
                "The specified container does not exist.",
            ));
        }
        let id = Self::record_id(&account, &container, &name);
        let parent = format!(
            "blob:{}/{}/",
            account.to_ascii_lowercase(),
            container.to_ascii_lowercase()
        );
        if op == "BlockBlob_Upload" {
            return self.upload(ctx, &id, &name, parent, input);
        }
        let Some(rec) = self.engine().get(&ctx.sandbox, BLOB, &id) else {
            return Ok(error(
                method,
                404,
                "BlobNotFound",
                "The specified blob does not exist.",
            ));
        };
        Ok(match op {
            "Blob_GetProperties" | "Blob_Download" => {
                let data = base64::engine::general_purpose::STANDARD
                    .decode(rec.body["data"].as_str().unwrap_or_default())
                    .unwrap_or_default();
                let mut out = OpOutput::empty(200);
                out.headers = self.headers(&rec.body);
                out.headers
                    .push(("content-length".into(), data.len().to_string()));
                if op == "Blob_Download" {
                    out.body = Body::Bytes {
                        content_type: rec.body["content"]["content-type"]
                            .as_str()
                            .unwrap_or("application/octet-stream")
                            .into(),
                        data: data.into(),
                    };
                }
                out
            }
            "Blob_Delete" => {
                self.engine().delete(&ctx.sandbox, BLOB, &id);
                let mut out = OpOutput::empty(202);
                out.headers
                    .push(("x-ms-delete-type-permanent".into(), "true".into()));
                out
            }
            "Blob_SetMetadata" | "Blob_SetHTTPHeaders" | "Blob_SetTier" => {
                return self.update(ctx, rec, op, input)
            }
            _ => return Err(CloudError::not_implemented("blob", op)),
        })
    }
}

/// MD5 of `data` (RFC 1321), for `Content-MD5`.
fn md5(data: &[u8]) -> [u8; 16] {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5,
        9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10,
        15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    let k: Vec<u32> = (0..64)
        .map(|i| ((i as f64 + 1.0).sin().abs() * 4_294_967_296.0) as u32)
        .collect();
    let mut msg = data.to_vec();
    let bits = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bits.to_le_bytes());
    let (mut a0, mut b0, mut c0, mut d0) = (
        0x6745_2301u32,
        0xefcd_ab89u32,
        0x98ba_dcfeu32,
        0x1032_5476u32,
    );
    for chunk in msg.chunks(64) {
        let m: Vec<u32> = chunk
            .chunks(4)
            .map(|w| u32::from_le_bytes([w[0], w[1], w[2], w[3]]))
            .collect();
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i / 16 {
                0 => ((b & c) | (!b & d), i),
                1 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                2 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let f = f.wrapping_add(a).wrapping_add(k[i]).wrapping_add(m[g]);
            a = d;
            d = c;
            c = b;
            b = b.wrapping_add(f.rotate_left(S[i]));
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }
    let mut out = [0u8; 16];
    for (i, w) in [a0, b0, c0, d0].iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
    }
    out
}

#[async_trait::async_trait]
impl ServiceFacade for Blob {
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
        self.handle(ctx, meta.name, &input)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn md5_matches_rfc_vectors() {
        let hex = |d: [u8; 16]| d.iter().map(|b| format!("{b:02x}")).collect::<String>();
        assert_eq!(hex(md5(b"")), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(hex(md5(b"abc")), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(
            hex(md5(
                b"12345678901234567890123456789012345678901234567890123456789012345678901234567890"
            )),
            "57edf4a22be3c955ac49da2e2107b67a"
        );
    }
}
