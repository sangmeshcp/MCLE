//! The configuration a delivery stream accepts, and the object names it writes.

use crate::invalid;
use mcle_sdk::CloudError;
use serde_json::{json, Value};
use time::OffsetDateTime;

const MAX_PREFIX: usize = 1024;

/// The destination's configuration, with defaults filled in.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct S3 {
    pub role: String,
    pub bucket_arn: String,
    pub prefix: String,
    pub error_prefix: String,
    pub size_mb: u64,
    pub interval_s: u64,
    pub gzip: bool,
    pub extension: String,
    /// As sent; AWS leaves it out of descriptions when it was not.
    #[serde(default)]
    pub time_zone: String,
    pub processing: Value,
}

pub(crate) struct Transform {
    pub function: String,
    pub role: String,
    pub retries: u64,
}

impl S3 {
    pub fn bucket(&self) -> &str {
        self.bucket_arn.rsplit(':').next().unwrap_or_default()
    }

    pub fn delimiter(&self) -> bool {
        processors(&self.processing).any(|p| p["Type"] == "AppendDelimiterToRecord")
    }

    pub fn transform(&self) -> Option<Transform> {
        let p = processors(&self.processing).find(|p| p["Type"] == "Lambda")?;
        let parameter = |name: &str| {
            p["Parameters"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|x| x["ParameterName"] == name)
                .and_then(|x| x["ParameterValue"].as_str())
        };
        Some(Transform {
            function: parameter("LambdaArn")?.to_string(),
            role: parameter("RoleArn").unwrap_or(&self.role).to_string(),
            retries: parameter("NumberOfRetries")
                .and_then(|v| v.parse().ok())
                .unwrap_or(3),
        })
    }
}

fn processors(processing: &Value) -> impl Iterator<Item = &Value> {
    let on = processing["Enabled"] == true;
    processing["Processors"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(move |_| on)
}

/// Members MCLE accepts in an S3 destination, besides those switched off.
const KNOWN: [&str; 9] = [
    "RoleARN",
    "BucketARN",
    "Prefix",
    "ErrorOutputPrefix",
    "BufferingHints",
    "CompressionFormat",
    "FileExtension",
    "ProcessingConfiguration",
    "CustomTimeZone",
];

fn off(member: &str, v: &Value) -> bool {
    match member {
        "EncryptionConfiguration" => {
            v["NoEncryptionConfig"] == "NoEncryption" && v["KMSEncryptionConfig"].is_null()
        }
        "CloudWatchLoggingOptions" => v["Enabled"] != true,
        "S3BackupMode" => v == "Disabled",
        "DataFormatConversionConfiguration" | "DynamicPartitioningConfiguration" => {
            v["Enabled"] == false
        }
        _ => false,
    }
}

fn check_processing(p: &Value) -> Result<(), CloudError> {
    for processor in processors(p) {
        let kind = processor["Type"].as_str().unwrap_or_default();
        let allowed: &[&str] = match kind {
            "Lambda" => &[
                "LambdaArn",
                "RoleArn",
                "NumberOfRetries",
                "BufferSizeInMBs",
                "BufferIntervalInSeconds",
            ],
            "AppendDelimiterToRecord" => &["Delimiter"],
            _ => return Err(invalid(format!("MCLE does not support {kind} processors"))),
        };
        for x in processor["Parameters"].as_array().into_iter().flatten() {
            let name = x["ParameterName"].as_str().unwrap_or_default();
            let value = x["ParameterValue"].as_str().unwrap_or_default();
            let ok = allowed.contains(&name)
                && match name {
                    "LambdaArn" => value.starts_with("arn:aws:lambda:"),
                    "NumberOfRetries" => value.parse::<u64>().is_ok_and(|n| n <= 5),
                    "Delimiter" => value == "\\n",
                    _ => true,
                };
            if !ok {
                return Err(invalid(format!(
                    "Unsupported processor parameter {name}={value}"
                )));
            }
        }
        if kind == "Lambda"
            && !processor["Parameters"]
                .as_array()
                .is_some_and(|a| a.iter().any(|x| x["ParameterName"] == "LambdaArn"))
        {
            return Err(invalid("A Lambda processor needs LambdaArn"));
        }
    }
    Ok(())
}

/// A new or updated destination from a request's configuration, over `old`.
pub(crate) fn destination(b: &Value, old: Option<&S3>) -> Result<S3, CloudError> {
    let members = b
        .as_object()
        .ok_or_else(|| invalid("an S3 destination configuration is required"))?;
    for (k, v) in members {
        if !v.is_null() && !KNOWN.contains(&k.as_str()) && !off(k, v) {
            return Err(invalid(format!(
                "MCLE does not support this value of {k} in an S3 destination"
            )));
        }
    }
    if b["CustomTimeZone"]
        .as_str()
        .is_some_and(|z| !z.is_empty() && z != "UTC")
    {
        return Err(invalid("MCLE writes object names in UTC only"));
    }
    let text = |m: &str, old: Option<&String>| {
        b[m].as_str()
            .map(str::to_string)
            .or_else(|| old.cloned())
            .unwrap_or_default()
    };
    let number = |m: &str, old: Option<u64>, default: u64, min: u64, max: u64| match &b
        ["BufferingHints"][m]
    {
        Value::Null => Ok(old.unwrap_or(default)),
        v => v
            .as_u64()
            .filter(|n| (min..=max).contains(n))
            .ok_or_else(|| invalid(format!("{m} must be between {min} and {max}"))),
    };
    let gzip = match b["CompressionFormat"].as_str() {
        None => old.is_some_and(|o| o.gzip),
        Some("UNCOMPRESSED") => false,
        Some("GZIP") => true,
        Some(other) => {
            return Err(invalid(format!(
                "MCLE does not support {other} compression"
            )))
        }
    };
    let out = S3 {
        role: text("RoleARN", old.map(|o| &o.role)),
        bucket_arn: text("BucketARN", old.map(|o| &o.bucket_arn)),
        prefix: text("Prefix", old.map(|o| &o.prefix)),
        error_prefix: text("ErrorOutputPrefix", old.map(|o| &o.error_prefix)),
        size_mb: number("SizeInMBs", old.map(|o| o.size_mb), 5, 1, 128)?,
        interval_s: number("IntervalInSeconds", old.map(|o| o.interval_s), 300, 0, 900)?,
        gzip,
        extension: text("FileExtension", old.map(|o| &o.extension)),
        time_zone: text("CustomTimeZone", old.map(|o| &o.time_zone)),
        processing: match &b["ProcessingConfiguration"] {
            Value::Null => old.map_or(Value::Null, |o| o.processing.clone()),
            v => v.clone(),
        },
    };
    if out.role.is_empty() {
        return Err(invalid("RoleARN is required"));
    }
    if !out.bucket_arn.starts_with("arn:aws:s3:::") || out.bucket().is_empty() {
        return Err(invalid("BucketARN must be the ARN of a bucket"));
    }
    if !out.extension.is_empty()
        && !(out.extension.starts_with('.')
            && out.extension.len() <= 128
            && out
                .extension
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"!-_.*'()".contains(&c)))
    {
        return Err(invalid("FileExtension must start with a period"));
    }
    check_processing(&out.processing)?;
    let sample = OffsetDateTime::UNIX_EPOCH;
    expand(&out.prefix, sample, None, &|| String::new()).map_err(invalid)?;
    expand(&out.error_prefix, sample, Some("sample"), &|| String::new()).map_err(invalid)?;
    Ok(out)
}

impl S3 {
    pub fn describe(&self, extended: bool) -> Value {
        let mut out = json!({
            "RoleARN": self.role,
            "BucketARN": self.bucket_arn,
            "Prefix": self.prefix,
            "ErrorOutputPrefix": self.error_prefix,
            "BufferingHints": {"SizeInMBs": self.size_mb, "IntervalInSeconds": self.interval_s},
            "CompressionFormat": if self.gzip { "GZIP" } else { "UNCOMPRESSED" },
            "EncryptionConfiguration": {"NoEncryptionConfig": "NoEncryption"},
            "CloudWatchLoggingOptions": {"Enabled": false},
        });
        if extended {
            out["S3BackupMode"] = json!("Disabled");
            if !self.processing.is_null() {
                out["ProcessingConfiguration"] = self.processing.clone();
            }
            if !self.extension.is_empty() {
                out["FileExtension"] = json!(self.extension);
            }
            if !self.time_zone.is_empty() {
                out["CustomTimeZone"] = json!(self.time_zone);
            }
        }
        out
    }
}

/// A Java date pattern's numeric letters and quoted text.
fn timestamp(pattern: &str, at: OffsetDateTime) -> Result<String, String> {
    let mut out = String::new();
    let mut rest = pattern;
    while let Some(c) = rest.chars().next() {
        if c == '\'' {
            let (quoted, after) = rest[1..]
                .split_once('\'')
                .ok_or("unterminated quote in a timestamp pattern")?;
            out.push_str(quoted);
            rest = after;
            continue;
        }
        let n = rest.chars().take_while(|x| *x == c).count();
        let value = match (c, n) {
            ('y', 4) => i64::from(at.year()),
            ('M', 2) => i64::from(u8::from(at.month())),
            ('d', 2) => i64::from(at.day()),
            ('D', 3) => i64::from(at.ordinal()),
            ('H', 2) => i64::from(at.hour()),
            ('m', 2) => i64::from(at.minute()),
            ('s', 2) => i64::from(at.second()),
            _ if c.is_ascii_alphabetic() => {
                return Err(format!(
                    "MCLE does not support '{}' in a timestamp pattern",
                    &rest[..n]
                ))
            }
            _ => {
                out.push_str(&rest[..c.len_utf8() * n]);
                rest = &rest[c.len_utf8() * n..];
                continue;
            }
        };
        out.push_str(&format!("{value:0n$}"));
        rest = &rest[n..];
    }
    Ok(out)
}

/// A prefix up to its first expression.
pub(crate) fn literal_part(prefix: &str) -> &str {
    prefix.split("!{").next().unwrap_or_default()
}

/// A prefix with its `!{…}` expressions filled in. A prefix without a timestamp expression has
/// `yyyy/MM/dd/HH/` added. `error` is the error output type, for the error prefix.
pub(crate) fn expand(
    prefix: &str,
    at: OffsetDateTime,
    error: Option<&str>,
    random: &dyn Fn() -> String,
) -> Result<String, String> {
    if prefix.len() > MAX_PREFIX {
        return Err(format!("a prefix is longer than {MAX_PREFIX} characters"));
    }
    let mut out = String::new();
    let mut rest = prefix;
    let mut dated = false;
    while let Some(i) = rest.find("!{") {
        out.push_str(&rest[..i]);
        let (expression, after) = rest[i + 2..]
            .split_once('}')
            .ok_or("unterminated !{ in a prefix")?;
        match expression.split_once(':') {
            Some(("timestamp", pattern)) => {
                out.push_str(&timestamp(pattern, at)?);
                dated = true;
            }
            Some(("firehose", "random-string")) => out.push_str(&random()),
            Some(("firehose", "error-output-type")) if error.is_some() => {
                out.push_str(error.unwrap_or_default());
            }
            _ => return Err(format!("MCLE does not support !{{{expression}}} here")),
        }
        rest = after;
    }
    out.push_str(rest);
    if !dated {
        out.push_str(&timestamp("yyyy/MM/dd/HH/", at)?);
    }
    Ok(out)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn prefixes() {
        let at = OffsetDateTime::from_unix_timestamp(1_900_000_000).unwrap();
        let r = || "rand".to_string();
        assert_eq!(expand("a/", at, None, &r).unwrap(), "a/2030/03/17/17/");
        assert_eq!(
            expand(
                "y=!{timestamp:yyyy}/!{timestamp:'h='HH}/!{firehose:random-string}/",
                at,
                None,
                &r
            )
            .unwrap(),
            "y=2030/h=17/rand/"
        );
        assert!(expand("!{firehose:error-output-type}", at, None, &r).is_err());
        assert!(expand("!{timestamp:QQ}", at, None, &r).is_err());
        assert!(expand("!{", at, None, &r).is_err());
    }
}
