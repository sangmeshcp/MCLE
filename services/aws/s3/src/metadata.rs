//! The bucket's ABAC setting and its S3 Metadata configuration. Both live on the bucket record.
//! No S3 Tables are created: the configuration is stored and reported.

use mcle_sdk::error::ErrorKind;
use mcle_sdk::io::Body;
use mcle_sdk::{CloudError, OpInput, OpOutput};
use serde_json::{json, Value};

const NS: &str = "http://s3.amazonaws.com/doc/2006-03-01/";
const ABAC: &str = "AbacStatus";
const METADATA: &str = "_MetadataConfiguration";

pub fn handles(op: &str) -> bool {
    matches!(
        op,
        "PutBucketAbac"
            | "GetBucketAbac"
            | "CreateBucketMetadataConfiguration"
            | "GetBucketMetadataConfiguration"
            | "DeleteBucketMetadataConfiguration"
            | "UpdateBucketMetadataJournalTableConfiguration"
            | "UpdateBucketMetadataInventoryTableConfiguration"
            | "UpdateBucketMetadataAnnotationTableConfiguration"
    )
}

fn fail(kind: ErrorKind, status: u16, code: &str, msg: &str) -> CloudError {
    CloudError::new(kind, msg)
        .with_code(code)
        .with_status(status)
}

fn malformed() -> CloudError {
    fail(
        ErrorKind::InvalidArgument,
        400,
        "MalformedXML",
        "The XML you provided was not well-formed or did not validate against our published schema",
    )
}

fn invalid(msg: &str) -> CloudError {
    fail(ErrorKind::InvalidArgument, 400, "InvalidArgument", msg)
}

fn reply(status: u16, data: String) -> OpOutput {
    OpOutput {
        status,
        headers: vec![],
        body: Body::Text {
            content_type: "application/xml".into(),
            data,
        },
    }
}

/// The request's payload element `name`, whether or not the body is wrapped in it.
fn payload<'a>(input: &'a OpInput, name: &str) -> &'a Value {
    input.body.get(name).unwrap_or(&input.body)
}

fn one_of<'a>(v: &'a Value, allowed: &[&str]) -> Result<&'a str, CloudError> {
    v.as_str()
        .filter(|s| allowed.contains(s))
        .ok_or_else(malformed)
}

fn check_encryption(v: &Value) -> Result<(), CloudError> {
    if v.is_null() {
        return Ok(());
    }
    let algorithm = one_of(&v["SseAlgorithm"], &["aws:kms", "AES256"])?;
    if (algorithm == "aws:kms") != v["KmsKeyArn"].is_string() {
        return Err(invalid(
            "KmsKeyArn must be given with aws:kms encryption, and only with it",
        ));
    }
    Ok(())
}

fn expiration(v: &Value) -> Result<Value, CloudError> {
    let state = one_of(&v["Expiration"], &["ENABLED", "DISABLED"])?;
    let days = v["Days"]
        .as_i64()
        .or_else(|| v["Days"].as_str().and_then(|d| d.parse().ok()));
    match (state, days) {
        ("ENABLED", Some(d)) if (7..=2_147_483_647).contains(&d) => {
            Ok(json!({"Expiration": state, "Days": d}))
        }
        ("DISABLED", None) => Ok(json!({"Expiration": state})),
        _ => Err(invalid(
            "Days must be at least 7 when record expiration is enabled, and absent otherwise",
        )),
    }
}

/// The inventory or annotation table settings.
fn optional_table(v: &Value) -> Result<Value, CloudError> {
    let state = one_of(&v["ConfigurationState"], &["ENABLED", "DISABLED"])?;
    check_encryption(&v["EncryptionConfiguration"])?;
    let mut out = json!({"ConfigurationState": state});
    for k in ["EncryptionConfiguration", "Role"] {
        if let Some(x) = v.get(k) {
            out[k] = x.clone();
        }
    }
    Ok(out)
}

fn element(name: &str, v: &str) -> String {
    format!("<{name}>{}</{name}>", mcle_s3::escape(v))
}

/// `(account, region, bucket)` name the made-up table bucket AWS would keep the tables in.
fn result(config: &Value, account: &str, region: &str, bucket: &str) -> String {
    let store = format!("arn:aws:s3tables:{region}:{account}:bucket/aws-s3");
    let namespace = format!("b_{}", bucket.replace('.', "-"));
    let table = |name: &str| format!("{store}/table/{namespace}-{name}");
    let status = |name: &str, state: Option<&Value>| {
        let mut x = String::new();
        if let Some(state) = state {
            let state = state["ConfigurationState"].as_str().unwrap_or("DISABLED");
            x.push_str(&element("ConfigurationState", state));
            if state != "ENABLED" {
                return x;
            }
        }
        x.push_str(&element("TableStatus", "ACTIVE"));
        x.push_str(&element("TableName", name));
        x.push_str(&element("TableArn", &table(name)));
        x
    };
    let journal = &config["Journal"]["RecordExpiration"];
    let mut expiry = element(
        "Expiration",
        journal["Expiration"].as_str().unwrap_or("DISABLED"),
    );
    if let Some(days) = journal["Days"].as_i64() {
        expiry.push_str(&element("Days", &days.to_string()));
    }
    let mut x = format!(
        "<DestinationResult>{}{}{}</DestinationResult><JournalTableConfigurationResult>{}<RecordExpiration>{expiry}</RecordExpiration></JournalTableConfigurationResult>",
        element("TableBucketType", "aws"),
        element("TableBucketArn", &store),
        element("TableNamespace", &namespace),
        status("journal", None),
    );
    for (field, name, element_name) in [
        (
            "Inventory",
            "inventory",
            "InventoryTableConfigurationResult",
        ),
        (
            "Annotation",
            "annotation",
            "AnnotationTableConfigurationResult",
        ),
    ] {
        if let Some(t) = config.get(field) {
            x.push_str(&format!(
                "<{element_name}>{}</{element_name}>",
                status(name, Some(t))
            ));
        }
    }
    format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<GetBucketMetadataConfigurationResult xmlns=\"{NS}\"><MetadataConfigurationResult>{x}</MetadataConfigurationResult></GetBucketMetadataConfigurationResult>")
}

/// Applies an operation to the bucket body; returns the new body (when changed) and the reply.
pub fn handle(
    op: &str,
    input: &OpInput,
    body: &Value,
    (account, region, bucket): (&str, &str, &str),
) -> Result<(Option<Value>, OpOutput), CloudError> {
    let mut b = body.clone();
    let config = body.get(METADATA);
    let existing = || {
        config.cloned().ok_or_else(|| {
            fail(
                ErrorKind::NotFound,
                404,
                "MetadataConfigurationNotFound",
                "The metadata configuration was not found",
            )
        })
    };
    let out = match op {
        "PutBucketAbac" => {
            let status = one_of(&payload(input, ABAC)["Status"], &["Enabled", "Disabled"])?;
            b[ABAC] = json!(status);
            reply(200, String::new())
        }
        "GetBucketAbac" => {
            let status = body[ABAC].as_str().unwrap_or("Disabled");
            return Ok((
                None,
                reply(
                    200,
                    format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<AbacStatus xmlns=\"{NS}\">{}</AbacStatus>", element("Status", status)),
                ),
            ));
        }
        "CreateBucketMetadataConfiguration" => {
            if config.is_some() {
                return Err(fail(
                    ErrorKind::Conflict,
                    409,
                    "MetadataConfigurationAlreadyExists",
                    "A metadata configuration already exists for this bucket",
                ));
            }
            let given = payload(input, "MetadataConfiguration");
            let journal = &given["JournalTableConfiguration"];
            check_encryption(&journal["EncryptionConfiguration"])?;
            let mut stored = json!({"Journal": {
                "RecordExpiration": expiration(&journal["RecordExpiration"])?,
            }});
            for (field, name) in [
                ("Inventory", "InventoryTableConfiguration"),
                ("Annotation", "AnnotationTableConfiguration"),
            ] {
                if let Some(t) = given.get(name) {
                    stored[field] = optional_table(t)?;
                }
            }
            b[METADATA] = stored;
            reply(200, String::new())
        }
        "GetBucketMetadataConfiguration" => {
            return Ok((
                None,
                reply(200, result(&existing()?, account, region, bucket)),
            ));
        }
        "DeleteBucketMetadataConfiguration" => {
            existing()?;
            if let Some(o) = b.as_object_mut() {
                o.remove(METADATA);
            }
            reply(204, String::new())
        }
        _ => {
            let mut stored = existing()?;
            if op.contains("Journal") {
                let given = payload(input, "JournalTableConfiguration");
                stored["Journal"]["RecordExpiration"] = expiration(&given["RecordExpiration"])?;
            } else if op.contains("Inventory") {
                stored["Inventory"] =
                    optional_table(payload(input, "InventoryTableConfiguration"))?;
            } else {
                stored["Annotation"] =
                    optional_table(payload(input, "AnnotationTableConfiguration"))?;
            }
            b[METADATA] = stored;
            reply(200, String::new())
        }
    };
    Ok((Some(b), out))
}
