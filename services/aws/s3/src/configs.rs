//! Bucket configurations kept by id: metrics, analytics, inventory and intelligent tiering.

use mcle_sdk::error::ErrorKind;
use mcle_sdk::io::Body;
use mcle_sdk::{CloudError, OpOutput};
use serde_json::{json, Value};

const NS: &str = "http://s3.amazonaws.com/doc/2006-03-01/";

/// `(name in the operation, field of the bucket record, list result element)`.
const KINDS: [(&str, &str, &str); 4] = [
    (
        "BucketMetricsConfiguration",
        "_MetricsConfigurations",
        "ListMetricsConfigurationsResult",
    ),
    (
        "BucketAnalyticsConfiguration",
        "_AnalyticsConfigurations",
        "ListBucketAnalyticsConfigurationsResult",
    ),
    (
        "BucketInventoryConfiguration",
        "_InventoryConfigurations",
        "ListInventoryConfigurationsResult",
    ),
    (
        "BucketIntelligentTieringConfiguration",
        "_IntelligentTieringConfigurations",
        "ListBucketIntelligentTieringConfigurationsResult",
    ),
];

pub fn handles(op: &str) -> bool {
    KINDS.iter().any(|(name, _, _)| op.contains(name))
}

fn xml(status: u16, data: String) -> OpOutput {
    OpOutput {
        status,
        headers: vec![],
        body: Body::Text {
            content_type: "application/xml".into(),
            data,
        },
    }
}

/// The request document without its XML declaration, so it can be re-emitted verbatim.
fn document(raw: &[u8]) -> String {
    let s = String::from_utf8_lossy(raw);
    let s = s.trim();
    match s.strip_prefix("<?xml") {
        Some(rest) => rest.split_once("?>").map(|(_, r)| r).unwrap_or(rest),
        None => s,
    }
    .trim()
    .to_string()
}

fn missing(id: &str) -> CloudError {
    CloudError::new(
        ErrorKind::NotFound,
        format!("The specified configuration does not exist: {id}"),
    )
    .with_code("NoSuchConfiguration")
    .with_status(404)
}

/// Applies a configuration operation to the bucket body; returns the new body (when changed) and the reply.
pub fn handle(
    op: &str,
    id: &str,
    raw: &[u8],
    body: &Value,
) -> Result<(Option<Value>, OpOutput), CloudError> {
    let (_, field, list) = KINDS
        .into_iter()
        .find(|(name, _, _)| op.contains(name))
        .ok_or_else(|| CloudError::internal(op))?;
    let mut configs = body[field].as_object().cloned().unwrap_or_default();
    match op.split("Bucket").next() {
        Some("Put") => {
            configs.insert(id.to_string(), json!(document(raw)));
            let mut b = body.clone();
            b[field] = Value::Object(configs);
            Ok((Some(b), xml(200, String::new())))
        }
        Some("Delete") => {
            configs.remove(id).ok_or_else(|| missing(id))?;
            let mut b = body.clone();
            b[field] = Value::Object(configs);
            Ok((Some(b), xml(204, String::new())))
        }
        Some("Get") => {
            let doc = configs
                .get(id)
                .and_then(Value::as_str)
                .ok_or_else(|| missing(id))?;
            Ok((None, xml(200, doc.to_string())))
        }
        _ => {
            let items: String = configs.values().filter_map(Value::as_str).collect();
            Ok((
                None,
                xml(
                    200,
                    format!(
                        "<{list} xmlns=\"{NS}\"><IsTruncated>false</IsTruncated>{items}</{list}>"
                    ),
                ),
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // verifies(L1): aws/s3: PutBucketMetricsConfiguration, GetBucketMetricsConfiguration, ListBucketMetricsConfigurations, DeleteBucketMetricsConfiguration
    #[test]
    fn put_get_list_delete() {
        let doc = b"<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<MetricsConfiguration xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\"><Id>a</Id></MetricsConfiguration>";
        let (b, _) = handle("PutBucketMetricsConfiguration", "a", doc, &json!({})).unwrap();
        let b = b.unwrap();
        let (_, out) = handle("GetBucketMetricsConfiguration", "a", b"", &b).unwrap();
        let Body::Text { data, .. } = out.body else {
            panic!()
        };
        assert!(data.starts_with("<MetricsConfiguration"));
        let (_, out) = handle("ListBucketMetricsConfigurations", "", b"", &b).unwrap();
        let Body::Text { data, .. } = out.body else {
            panic!()
        };
        assert!(data.contains("<Id>a</Id>"));
        let (b, out) = handle("DeleteBucketMetricsConfiguration", "a", b"", &b).unwrap();
        assert_eq!(out.status, 204);
        let err = handle("GetBucketMetricsConfiguration", "a", b"", &b.unwrap()).unwrap_err();
        assert_eq!(err.code, "NoSuchConfiguration");
    }
}
