#![forbid(unsafe_code)]

mod containers;
mod events;
#[path = "../gen/mod.rs"]
pub mod gen;
mod objects;

use mcle_engine_crud::{CrudEngine, GenericCrudFacade, NoShaper};
use mcle_sdk::crud::CrudTarget;
use mcle_sdk::{
    Body, CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext,
    RouteTable, ServiceFacade, ServiceManifest,
};
use objects::{Container, Objects};
use serde_json::{json, Map, Value};
use std::sync::Arc;

/// Record type the `storage` service keeps blob containers under (`storageAccounts/…/containers/…`).
const CONTAINER: &str = "container";
/// Record type the `storage` service keeps accounts under.
const ACCOUNT: &str = "account";
const SERVICE: &str = "blob_service";
const DEFAULT_PROPERTIES: &str = "<?xml version=\"1.0\" encoding=\"utf-8\"?><StorageServiceProperties><Logging><Version>1.0</Version><Read>false</Read><Write>false</Write><Delete>false</Delete><RetentionPolicy><Enabled>false</Enabled></RetentionPolicy></Logging><HourMetrics><Version>1.0</Version><Enabled>true</Enabled><IncludeAPIs>true</IncludeAPIs><RetentionPolicy><Enabled>true</Enabled><Days>7</Days></RetentionPolicy></HourMetrics><MinuteMetrics><Version>1.0</Version><Enabled>false</Enabled><RetentionPolicy><Enabled>false</Enabled></RetentionPolicy></MinuteMetrics><Cors /><DeleteRetentionPolicy><Enabled>false</Enabled></DeleteRetentionPolicy><StaticWebsite><Enabled>false</Enabled></StaticWebsite></StorageServiceProperties>";
pub(crate) const VERSION: &str = "2025-11-05";
/// Content headers a blob keeps, as set on upload (`x-ms-blob-<name>`) and returned (`<name>`).
pub(crate) const CONTENT: [&str; 5] = [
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
    objects: Objects,
    host: Host,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let _ = adapter;
    Arc::new(Blob {
        host: host.clone(),
        generic: GenericCrudFacade::new(
            host,
            &gen::MANIFEST,
            &gen::ROUTES,
            &gen::OPS,
            &gen::CRUD_RESOURCES,
            Arc::new(NoShaper),
        ),
        objects: Objects::new(host),
    })
}

pub(crate) fn header<'a>(input: &'a OpInput, name: &str) -> Option<&'a str> {
    input
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

pub(crate) fn metadata(input: &OpInput) -> Map<String, Value> {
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
pub(crate) fn error(method: &str, status: u16, code: &str, message: &str) -> OpOutput {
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
            let previous = current
                .as_ref()
                .and_then(|r| r.body["xml"].as_str())
                .unwrap_or(DEFAULT_PROPERTIES);
            let body = json!({ "xml": merge_properties(previous, &xml) });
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
        if matches!(
            op,
            "Container_Create"
                | "Container_Delete"
                | "Container_GetProperties"
                | "Container_SetMetadata"
        ) {
            return self.container_op(ctx, op, &account, &container, input);
        }
        if !self.container_exists(ctx, &account, &container) {
            return Ok(error(
                method,
                404,
                "ContainerNotFound",
                "The specified container does not exist.",
            ));
        }
        let c = Container {
            key: Objects::bucket_key(&account, &container),
            versioning: Objects::versioning(self.engine(), &ctx.sandbox, &account),
            account,
            name: container,
        };
        self.objects.adopt_legacy(self.engine(), &ctx.sandbox, &c)?;
        self.objects.sweep(self.engine(), ctx, &c);
        let version = input.query("versionid").filter(|v| !v.is_empty());
        let before = (op == "Blob_Delete")
            .then(|| {
                self.objects
                    .engine
                    .get(&ctx.sandbox, &c.key, &name, version)
                    .ok()
            })
            .flatten();
        let out = self.objects.serve(ctx, op, &c, &name, input)?;
        if !(200..300).contains(&out.status) {
            return Ok(out);
        }
        let api = match op {
            "BlockBlob_Upload" => "PutBlob",
            "BlockBlob_CommitBlockList" => "PutBlockList",
            "BlockBlob_PutBlobFromUrl" => "PutBlobFromUrl",
            "Blob_CopyFromURL" | "Blob_StartCopyFromURL" => "CopyBlob",
            "Blob_Delete" => "DeleteBlob",
            _ => return Ok(out),
        };
        let created = op != "Blob_Delete";
        let v = if created {
            self.objects
                .engine
                .get(&ctx.sandbox, &c.key, &name, None)
                .ok()
        } else {
            before
        };
        if let Some(v) = v {
            self.objects
                .raise(self.engine(), ctx, &c, &name, created, api, &v);
        }
        Ok(out)
    }
}

/// MD5 of `data` (RFC 1321), for `Content-MD5`.
pub(crate) fn md5(data: &[u8]) -> [u8; 16] {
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
const PROPERTY_SECTIONS: [&str; 7] = [
    "Logging",
    "HourMetrics",
    "MinuteMetrics",
    "Cors",
    "DefaultServiceVersion",
    "DeleteRetentionPolicy",
    "StaticWebsite",
];

fn strip_xml_comments(xml: &str) -> String {
    let mut out = String::with_capacity(xml.len());
    let mut rest = xml;
    while let Some(i) = rest.find("<!--") {
        out.push_str(&rest[..i]);
        match rest[i..].find("-->") {
            Some(j) => rest = &rest[i + j + 3..],
            None => return out,
        }
    }
    out.push_str(rest);
    out
}

/// The XML element for a top-level section, whether written `<T>..</T>` or `<T />`.
fn property_section(xml: &str, tag: &str) -> Option<String> {
    let xml = strip_xml_comments(xml);
    let open = format!("<{tag}");
    let mut from = 0;
    while let Some(i) = xml[from..].find(&open) {
        let start = from + i;
        let rest = &xml[start + open.len()..];
        match rest.chars().next() {
            Some('>' | '/' | ' ' | '\t' | '\r' | '\n') => {
                let close = format!("</{tag}>");
                let head_end = rest.find('>')?;
                if rest[..head_end].ends_with('/') {
                    return Some(xml[start..start + open.len() + head_end + 1].to_string());
                }
                let end = rest.find(&close)? + close.len();
                return Some(xml[start..start + open.len() + end].to_string());
            }
            _ => from = start + open.len(),
        }
    }
    None
}

/// Set replaces only the sections it carries; omitted ones keep their stored value.
fn merge_properties(previous: &str, update: &str) -> String {
    let mut out =
        String::from("<?xml version=\"1.0\" encoding=\"utf-8\"?><StorageServiceProperties>");
    for tag in &PROPERTY_SECTIONS {
        if let Some(section) =
            property_section(update, tag).or_else(|| property_section(previous, tag))
        {
            out.push_str(&section);
        }
    }
    out.push_str("</StorageServiceProperties>");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn property_sections_tolerate_whitespace_and_comments() {
        let prev = "<StorageServiceProperties><Cors><CorsRule/></Cors></StorageServiceProperties>";
        let merged = merge_properties(
            prev,
            "<StorageServiceProperties><Cors\n/></StorageServiceProperties>",
        );
        assert!(merged.contains("<Cors\n/>") && !merged.contains("CorsRule"));
        let c = property_section(
            "<StorageServiceProperties><Cors><!-- </Cors> --></Cors></StorageServiceProperties>",
            "Cors",
        )
        .unwrap();
        assert!(c.ends_with("</Cors>") && c.starts_with("<Cors>"));
    }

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
