//! AWS managed cache, origin request and response headers policies. They exist in every
//! account, can't be changed, and are commonly looked up by name.

use serde_json::{json, Value};

const MODIFIED: &str = "2020-10-27T22:13:56.000Z";

fn none(kind: &str) -> Value {
    json!({ format!("{kind}Behavior"): "none" })
}

fn whitelist(kind: &str, behavior: &str, names: &[&str]) -> Value {
    json!({
        format!("{kind}Behavior"): behavior,
        format!("{kind}s"): { "Quantity": names.len(), "Items": { kind: names } },
    })
}

fn cache(id: &str, name: &str, comment: &str, ttl: (u64, u64, u64), compress: bool) -> Value {
    json!({
        "Id": id,
        "ETag": "E23ZP02F085DFQ",
        "LastModifiedTime": MODIFIED,
        "Config": {
            "Comment": comment,
            "Name": name,
            "MinTTL": ttl.0,
            "DefaultTTL": ttl.1,
            "MaxTTL": ttl.2,
            "ParametersInCacheKeyAndForwardedToOrigin": {
                "EnableAcceptEncodingGzip": compress,
                "EnableAcceptEncodingBrotli": compress,
                "HeadersConfig": none("Header"),
                "CookiesConfig": none("Cookie"),
                "QueryStringsConfig": none("QueryString"),
            },
        },
    })
}

fn origin_request(id: &str, name: &str, comment: &str, headers: Value, all: bool) -> Value {
    let (cookies, query) = if all {
        (
            json!({ "CookieBehavior": "all" }),
            json!({ "QueryStringBehavior": "all" }),
        )
    } else {
        (none("Cookie"), none("QueryString"))
    };
    json!({
        "Id": id,
        "ETag": "E23ZP02F085DFQ",
        "LastModifiedTime": MODIFIED,
        "Config": {
            "Comment": comment,
            "Name": name,
            "HeadersConfig": headers,
            "CookiesConfig": cookies,
            "QueryStringsConfig": query,
        },
    })
}

fn response_headers(id: &str, name: &str, comment: &str, config: Value) -> Value {
    let mut c = config;
    c["Name"] = json!(name);
    c["Comment"] = json!(comment);
    json!({ "Id": id, "ETag": "E23ZP02F085DFQ", "LastModifiedTime": MODIFIED, "Config": c })
}

fn cors(preflight: bool) -> Value {
    let methods: &[&str] = if preflight {
        &["DELETE", "GET", "HEAD", "OPTIONS", "PATCH", "POST", "PUT"]
    } else {
        &["ALL"]
    };
    json!({
        "CorsConfig": {
            "AccessControlAllowOrigins": { "Quantity": 1, "Items": { "Origin": ["*"] } },
            "AccessControlAllowHeaders": { "Quantity": 1, "Items": { "Header": ["*"] } },
            "AccessControlAllowMethods": { "Quantity": methods.len(), "Items": { "Method": methods } },
            "AccessControlAllowCredentials": false,
            "AccessControlExposeHeaders": { "Quantity": 1, "Items": { "Header": ["*"] } },
            "OriginOverride": false,
        },
    })
}

fn security_headers() -> Value {
    json!({
        "SecurityHeadersConfig": {
            "XSSProtection": { "Override": false, "Protection": true, "ModeBlock": true },
            "FrameOptions": { "Override": false, "FrameOption": "SAMEORIGIN" },
            "ReferrerPolicy": { "Override": false, "ReferrerPolicy": "strict-origin-when-cross-origin" },
            "ContentTypeOptions": { "Override": true },
            "StrictTransportSecurity": {
                "Override": false,
                "IncludeSubdomains": false,
                "Preload": false,
                "AccessControlMaxAgeSec": 31536000,
            },
        },
    })
}

pub fn all(ty: &str) -> Vec<Value> {
    match ty {
        "cache-policy" => vec![
            cache(
                "658327ea-f89d-4fab-a63d-7e88639e58f6",
                "Managed-CachingOptimized",
                "Default policy when CF compression is enabled",
                (1, 86400, 31536000),
                true,
            ),
            cache(
                "4135ea2d-6df8-44a3-9df3-4b5a84be39ad",
                "Managed-CachingDisabled",
                "Policy with caching disabled",
                (0, 0, 0),
                false,
            ),
            cache(
                "b2884449-e4de-46a7-ac36-70bc7f1ddd6d",
                "Managed-CachingOptimizedForUncompressedObjects",
                "Default policy when compression is disabled",
                (1, 86400, 31536000),
                false,
            ),
        ],
        "origin-request-policy" => {
            vec![
            origin_request(
                "216adef6-5c7f-47e4-b989-5492eafa07d3",
                "Managed-AllViewer",
                "Policy to forward all parameters in viewer requests",
                json!({ "HeaderBehavior": "allViewer" }),
                true,
            ),
            origin_request(
                "88a5eaf4-2fd4-4709-b370-b4c650ea3fcf",
                "Managed-CORS-S3Origin",
                "Policy for origins that return CORS headers",
                whitelist(
                    "Header",
                    "whitelist",
                    &["origin", "access-control-request-headers", "access-control-request-method"],
                ),
                false,
            ),
            origin_request(
                "b689b0a8-53d0-40ab-baf2-68738e2966ac",
                "Managed-AllViewerExceptHostHeader",
                "Policy to forward all parameters in viewer requests except for the Host header",
                whitelist("Header", "allExcept", &["host"]),
                true,
            ),
        ]
        }
        "response-headers-policy" => vec![
            response_headers(
                "67f7725c-6f97-4210-82d7-5512b31e9d03",
                "Managed-SecurityHeadersPolicy",
                "Adds a set of security headers to every response",
                security_headers(),
            ),
            response_headers(
                "60669652-455b-4ae9-85a4-c4c02393f86c",
                "Managed-SimpleCORS",
                "Allows all origins for simple CORS requests",
                cors(false),
            ),
            response_headers(
                "5cc3b908-e619-4b99-88e5-2cf7f45965bd",
                "Managed-CORS-With-Preflight",
                "Allows all origins for CORS requests, including preflight requests",
                cors(true),
            ),
        ],
        _ => vec![],
    }
}

pub fn find(ty: &str, id: &str) -> Option<Value> {
    all(ty).into_iter().find(|p| p["Id"] == id)
}

pub fn by_name(ty: &str, name: &str) -> Option<Value> {
    all(ty).into_iter().find(|p| p["Config"]["Name"] == name)
}
