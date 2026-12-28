use super::*;

const SSE_DEFAULT: &[Prop] = &[
    p(
        "SSEAlgorithm",
        Kind::Enum(&["AES256", "aws:kms", "aws:kms:dsse"]),
    )
    .req(),
    p("KMSMasterKeyID", Kind::Str),
];
const SSE_RULE: &[Prop] = &[
    p("ServerSideEncryptionByDefault", Kind::Struct(SSE_DEFAULT)),
    p("BucketKeyEnabled", Kind::Bool),
];
const ENCRYPTION: &[Prop] = &[p(
    "ServerSideEncryptionConfiguration",
    Kind::List(&Kind::Struct(SSE_RULE)),
)
.req()];
const VERSIONING: &[Prop] = &[p("Status", Kind::Enum(&["Enabled", "Suspended"])).req()];
const PUBLIC_ACCESS: &[Prop] = &[
    p("BlockPublicAcls", Kind::Bool),
    p("BlockPublicPolicy", Kind::Bool),
    p("IgnorePublicAcls", Kind::Bool),
    p("RestrictPublicBuckets", Kind::Bool),
];
const NONCURRENT: &[Prop] = &[p("NoncurrentDays", Kind::Num).req()];
const ABORT: &[Prop] = &[p("DaysAfterInitiation", Kind::Num).req()];
const LIFECYCLE_RULE: &[Prop] = &[
    p("Id", Kind::Str),
    p("Status", Kind::Enum(&["Enabled", "Disabled"])).req(),
    p("Prefix", Kind::Str),
    p("ExpirationInDays", Kind::Num),
    p("ExpiredObjectDeleteMarker", Kind::Bool),
    p("NoncurrentVersionExpiration", Kind::Struct(NONCURRENT)),
    p("NoncurrentVersionExpirationInDays", Kind::Num),
    p("AbortIncompleteMultipartUpload", Kind::Struct(ABORT)),
];
const LIFECYCLE: &[Prop] = &[p("Rules", Kind::List(&Kind::Struct(LIFECYCLE_RULE))).req()];
const OWNERSHIP_RULE: &[Prop] = &[p(
    "ObjectOwnership",
    Kind::Enum(&[
        "BucketOwnerEnforced",
        "BucketOwnerPreferred",
        "ObjectWriter",
    ]),
)
.req()];
const OWNERSHIP: &[Prop] = &[p("Rules", Kind::List(&Kind::Struct(OWNERSHIP_RULE))).req()];
const CORS_RULE: &[Prop] = &[
    p("Id", Kind::Str),
    p("AllowedHeaders", Kind::List(&Kind::Str)),
    p("AllowedMethods", Kind::List(&Kind::Str)).req(),
    p("AllowedOrigins", Kind::List(&Kind::Str)).req(),
    p("ExposedHeaders", Kind::List(&Kind::Str)),
    p("MaxAge", Kind::Num),
];
const CORS: &[Prop] = &[p("CorsRules", Kind::List(&Kind::Struct(CORS_RULE))).req()];

const RULE_FILTER: &[Prop] = &[p("Name", Kind::Str).req(), p("Value", Kind::Str).req()];
const KEY_FILTER: &[Prop] = &[p("Rules", Kind::List(&Kind::Struct(RULE_FILTER))).req()];
const FILTER: &[Prop] = &[p("S3Key", Kind::Struct(KEY_FILTER)).req()];
const TO_FUNCTION: &[Prop] = &[
    p("Event", Kind::Str).req(),
    p("Function", Kind::Str).req(),
    p("Filter", Kind::Struct(FILTER)),
];
const TO_QUEUE: &[Prop] = &[
    p("Event", Kind::Str).req(),
    p("Queue", Kind::Str).req(),
    p("Filter", Kind::Struct(FILTER)),
];
const TO_TOPIC: &[Prop] = &[
    p("Event", Kind::Str).req(),
    p("Topic", Kind::Str).req(),
    p("Filter", Kind::Struct(FILTER)),
];
const NOTIFICATION: &[Prop] = &[
    p(
        "LambdaConfigurations",
        Kind::List(&Kind::Struct(TO_FUNCTION)),
    ),
    p("QueueConfigurations", Kind::List(&Kind::Struct(TO_QUEUE))),
    p("TopicConfigurations", Kind::List(&Kind::Struct(TO_TOPIC))),
];

pub static BUCKET: TypeDef = TypeDef {
    name: "AWS::S3::Bucket",
    props: &[
        p("BucketName", Kind::Str).fixed(),
        p("AccessControl", Kind::Enum(&["Private"])),
        p("BucketEncryption", Kind::Struct(ENCRYPTION)),
        p("VersioningConfiguration", Kind::Struct(VERSIONING)),
        p(
            "PublicAccessBlockConfiguration",
            Kind::Struct(PUBLIC_ACCESS),
        ),
        p("LifecycleConfiguration", Kind::Struct(LIFECYCLE)),
        p("OwnershipControls", Kind::Struct(OWNERSHIP)),
        p("CorsConfiguration", Kind::Struct(CORS)),
        p("NotificationConfiguration", Kind::Struct(NOTIFICATION)),
        p("Tags", TAGS),
    ],
    attributes: &[
        "Arn",
        "DomainName",
        "RegionalDomainName",
        "DualStackDomainName",
    ],
    handler: &Bucket,
};

struct Bucket;

fn physical(api: &Api<'_>, name: &str) -> Physical {
    Physical {
        id: name.to_string(),
        attributes: json!({
            "Arn": format!("arn:aws:s3:::{name}"),
            "DomainName": format!("{name}.s3.amazonaws.com"),
            "RegionalDomainName": format!("{name}.s3.{}.amazonaws.com", api.region()),
            "DualStackDomainName": format!("{name}.s3.dualstack.{}.amazonaws.com", api.region()),
        }),
        data: Value::Null,
    }
}

fn lifecycle_rule(r: &Value) -> Value {
    let mut out = Map::new();
    if !r["Id"].is_null() {
        out.insert("ID".into(), r["Id"].clone());
    }
    out.insert("Filter".into(), json!({"Prefix": text(&r["Prefix"])}));
    out.insert("Status".into(), r["Status"].clone());
    let mut expiration = Map::new();
    if !r["ExpirationInDays"].is_null() {
        expiration.insert("Days".into(), number(&r["ExpirationInDays"]));
    }
    if !r["ExpiredObjectDeleteMarker"].is_null() {
        expiration.insert(
            "ExpiredObjectDeleteMarker".into(),
            json!(boolean(&r["ExpiredObjectDeleteMarker"])),
        );
    }
    if !expiration.is_empty() {
        out.insert("Expiration".into(), Value::Object(expiration));
    }
    let noncurrent = match &r["NoncurrentVersionExpiration"]["NoncurrentDays"] {
        Value::Null => &r["NoncurrentVersionExpirationInDays"],
        days => days,
    };
    if !noncurrent.is_null() {
        out.insert(
            "NoncurrentVersionExpiration".into(),
            json!({"NoncurrentDays": number(noncurrent)}),
        );
    }
    if let Some(days) = r["AbortIncompleteMultipartUpload"].get("DaysAfterInitiation") {
        out.insert(
            "AbortIncompleteMultipartUpload".into(),
            json!({"DaysAfterInitiation": number(days)}),
        );
    }
    Value::Object(out)
}

fn cors_rule(r: &Value) -> Value {
    let mut out = Map::new();
    for (from, to) in [
        ("Id", "ID"),
        ("AllowedHeaders", "AllowedHeader"),
        ("AllowedMethods", "AllowedMethod"),
        ("AllowedOrigins", "AllowedOrigin"),
        ("ExposedHeaders", "ExposeHeader"),
        ("MaxAge", "MaxAgeSeconds"),
    ] {
        if !r[from].is_null() {
            out.insert(to.into(), r[from].clone());
        }
    }
    Value::Object(out)
}

/// The request body of `PutBucketNotificationConfiguration`.
fn notification(c: &Value) -> Value {
    let mut out = Map::new();
    for (from, element, target) in [
        (
            "LambdaConfigurations",
            "CloudFunctionConfiguration",
            ("Function", "CloudFunction"),
        ),
        (
            "QueueConfigurations",
            "QueueConfiguration",
            ("Queue", "Queue"),
        ),
        (
            "TopicConfigurations",
            "TopicConfiguration",
            ("Topic", "Topic"),
        ),
    ] {
        let entries: Vec<Value> = list(&c[from])
            .map(|x| {
                let mut e = json!({"Event": x["Event"], target.1: x[target.0]});
                let rules = &x["Filter"]["S3Key"]["Rules"];
                if !rules.is_null() {
                    e["Filter"] = json!({"S3Key": {"FilterRule": rules}});
                }
                e
            })
            .collect();
        if !entries.is_empty() {
            out.insert(element.into(), Value::Array(entries));
        }
    }
    Value::Object(out)
}

/// Applies every setting that differs, removing those the template no longer has.
async fn configure(api: &Api<'_>, name: &str, old: &Value, new: &Value) -> Result<(), StackError> {
    let fail = |e| failed("S3", e);
    let changed = |k: &str| old[k] != new[k];
    if changed("VersioningConfiguration") {
        let v = match new["VersioningConfiguration"].get("Status") {
            Some(s) => s.clone(),
            None => json!("Suspended"),
        };
        api.s3_xml(
            "PutBucketVersioning",
            name,
            "VersioningConfiguration",
            &json!({ "Status": v }),
        )
        .await
        .map_err(fail)?;
    }
    if changed("BucketEncryption") {
        match new["BucketEncryption"].get("ServerSideEncryptionConfiguration") {
            Some(rules) => {
                let rules: Vec<Value> = list(rules)
                    .map(|r| {
                        let mut out = Map::new();
                        if let Some(d) = r["ServerSideEncryptionByDefault"].as_object() {
                            out.insert(
                                "ApplyServerSideEncryptionByDefault".into(),
                                Value::Object(d.clone()),
                            );
                        }
                        if !r["BucketKeyEnabled"].is_null() {
                            out.insert(
                                "BucketKeyEnabled".into(),
                                json!(boolean(&r["BucketKeyEnabled"])),
                            );
                        }
                        Value::Object(out)
                    })
                    .collect();
                api.s3_xml(
                    "PutBucketEncryption",
                    name,
                    "ServerSideEncryptionConfiguration",
                    &json!({ "Rule": rules }),
                )
                .await
                .map_err(fail)?;
            }
            None => {
                api.s3("DeleteBucketEncryption", name, Vec::new())
                    .await
                    .map_err(fail)?;
            }
        }
    }
    if changed("PublicAccessBlockConfiguration") {
        match new["PublicAccessBlockConfiguration"].as_object() {
            Some(c) => {
                let c: Map<String, Value> = c
                    .iter()
                    .map(|(k, v)| (k.clone(), json!(boolean(v))))
                    .collect();
                api.s3_xml(
                    "PutPublicAccessBlock",
                    name,
                    "PublicAccessBlockConfiguration",
                    &Value::Object(c),
                )
                .await
                .map_err(fail)?;
            }
            None => {
                api.s3("DeletePublicAccessBlock", name, Vec::new())
                    .await
                    .map_err(fail)?;
            }
        }
    }
    if changed("OwnershipControls") {
        match new["OwnershipControls"].get("Rules") {
            Some(rules) => {
                api.s3_xml(
                    "PutBucketOwnershipControls",
                    name,
                    "OwnershipControls",
                    &json!({ "Rule": rules }),
                )
                .await
                .map_err(fail)?;
            }
            None => {
                api.s3("DeleteBucketOwnershipControls", name, Vec::new())
                    .await
                    .map_err(fail)?;
            }
        }
    }
    if changed("NotificationConfiguration") {
        api.s3_xml(
            "PutBucketNotificationConfiguration",
            name,
            "NotificationConfiguration",
            &notification(&new["NotificationConfiguration"]),
        )
        .await
        .map_err(fail)?;
    }
    if changed("LifecycleConfiguration") {
        match new["LifecycleConfiguration"].get("Rules") {
            Some(rules) => {
                let rules: Vec<Value> = list(rules).map(lifecycle_rule).collect();
                api.s3_xml(
                    "PutBucketLifecycleConfiguration",
                    name,
                    "LifecycleConfiguration",
                    &json!({ "Rule": rules }),
                )
                .await
                .map_err(fail)?;
            }
            None => {
                api.s3("DeleteBucketLifecycle", name, Vec::new())
                    .await
                    .map_err(fail)?;
            }
        }
    }
    if changed("CorsConfiguration") {
        match new["CorsConfiguration"].get("CorsRules") {
            Some(rules) => {
                let rules: Vec<Value> = list(rules).map(cors_rule).collect();
                api.s3_xml(
                    "PutBucketCors",
                    name,
                    "CORSConfiguration",
                    &json!({ "CORSRule": rules }),
                )
                .await
                .map_err(fail)?;
            }
            None => {
                api.s3("DeleteBucketCors", name, Vec::new())
                    .await
                    .map_err(fail)?;
            }
        }
    }
    let tags_now = tags(api, &new["Tags"]);
    if !tags_now.is_empty() {
        api.s3_xml(
            "PutBucketTagging",
            name,
            "Tagging",
            &json!({"TagSet": {"Tag": tag_list(&tags_now)}}),
        )
        .await
        .map_err(fail)?;
    } else if changed("Tags") {
        api.s3("DeleteBucketTagging", name, Vec::new())
            .await
            .map_err(fail)?;
    }
    Ok(())
}

#[async_trait::async_trait]
impl Handler for Bucket {
    async fn create(&self, api: &Api<'_>, props: &Value) -> Result<Physical, StackError> {
        let name = match &props["BucketName"] {
            Value::Null => api.name(63).to_ascii_lowercase().replace('_', "-"),
            v => text(v),
        };
        let found = exists("S3", api.s3("HeadBucket", &name, Vec::new()).await)?;
        claim(api, found.is_some(), "AWS::S3::Bucket", &name)?;
        if found.is_none() {
            let raw = match api.region() {
                "us-east-1" | "" => Vec::new(),
                r => format!("<CreateBucketConfiguration><LocationConstraint>{r}</LocationConstraint></CreateBucketConfiguration>")
                    .into_bytes(),
            };
            let params = vec![("Bucket".to_string(), name.clone())];
            let body = mcle_cloud_aws::xml::parse(&raw).unwrap_or(Value::Null);
            api.send("s3", "CreateBucket", params, body, raw)
                .await
                .map_err(|e| failed("S3", e))?;
        }
        let made = physical(api, &name);
        configure(api, &name, &Value::Null, props)
            .await
            .map_err(|e| e.with_physical(made.clone()))?;
        Ok(made)
    }

    async fn update(
        &self,
        api: &Api<'_>,
        current: &Physical,
        old: &Value,
        new: &Value,
    ) -> Result<Physical, StackError> {
        configure(api, &current.id, old, new).await?;
        Ok(current.clone())
    }

    async fn delete(&self, api: &Api<'_>, current: &Physical, _: &Value) -> Result<(), StackError> {
        gone("S3", api.s3("DeleteBucket", &current.id, Vec::new()).await)
    }
}

pub static BUCKET_POLICY: TypeDef = TypeDef {
    name: "AWS::S3::BucketPolicy",
    props: &[
        p("Bucket", Kind::Str).req().fixed(),
        p("PolicyDocument", Kind::Json).req(),
    ],
    attributes: &[],
    handler: &BucketPolicy,
};

struct BucketPolicy;

async fn put_policy(api: &Api<'_>, props: &Value) -> Result<Physical, StackError> {
    let bucket = text(&props["Bucket"]);
    let doc = match &props["PolicyDocument"] {
        Value::String(s) => s.clone(),
        v => v.to_string(),
    };
    api.s3("PutBucketPolicy", &bucket, doc.into_bytes())
        .await
        .map_err(|e| failed("S3", e))?;
    Ok(Physical {
        id: bucket,
        ..Default::default()
    })
}

#[async_trait::async_trait]
impl Handler for BucketPolicy {
    async fn create(&self, api: &Api<'_>, props: &Value) -> Result<Physical, StackError> {
        put_policy(api, props).await
    }
    async fn update(
        &self,
        api: &Api<'_>,
        _: &Physical,
        _: &Value,
        new: &Value,
    ) -> Result<Physical, StackError> {
        put_policy(api, new).await
    }
    async fn delete(&self, api: &Api<'_>, current: &Physical, _: &Value) -> Result<(), StackError> {
        gone(
            "S3",
            api.s3("DeleteBucketPolicy", &current.id, Vec::new()).await,
        )
    }
}
