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
        format!("{kind}s"): { "Quantity": names.len(), "Items": { "Name": names } },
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

/// Caching that follows the origin's `Cache-Control`.
fn origin_controlled(id: &str, name: &str, comment: &str, query: Value) -> Value {
    let mut p = cache(id, name, comment, (0, 0, 31536000), true);
    let key = &mut p["Config"]["ParametersInCacheKeyAndForwardedToOrigin"];
    key["HeadersConfig"] = whitelist(
        "Header",
        "whitelist",
        &[
            "host",
            "origin",
            "x-http-method-override",
            "x-http-method",
            "x-method-override",
        ],
    );
    key["CookiesConfig"] = json!({ "CookieBehavior": "all" });
    key["QueryStringsConfig"] = query;
    p
}

const CLOUDFRONT_HEADERS: [&str; 21] = [
    "CloudFront-Forwarded-Proto",
    "CloudFront-Is-Android-Viewer",
    "CloudFront-Is-Desktop-Viewer",
    "CloudFront-Is-IOS-Viewer",
    "CloudFront-Is-Mobile-Viewer",
    "CloudFront-Is-SmartTV-Viewer",
    "CloudFront-Is-Tablet-Viewer",
    "CloudFront-Viewer-ASN",
    "CloudFront-Viewer-Address",
    "CloudFront-Viewer-City",
    "CloudFront-Viewer-Country",
    "CloudFront-Viewer-Country-Name",
    "CloudFront-Viewer-Country-Region",
    "CloudFront-Viewer-Country-Region-Name",
    "CloudFront-Viewer-Http-Version",
    "CloudFront-Viewer-Latitude",
    "CloudFront-Viewer-Longitude",
    "CloudFront-Viewer-Metro-Code",
    "CloudFront-Viewer-Postal-Code",
    "CloudFront-Viewer-TLS",
    "CloudFront-Viewer-Time-Zone",
];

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

fn with_security(mut config: Value) -> Value {
    config["SecurityHeadersConfig"] = security_headers()["SecurityHeadersConfig"].take();
    config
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
            origin_controlled(
                "83da9c7e-98b4-4e11-a168-04f0df8e2c65",
                "Managed-UseOriginCacheControlHeaders",
                "Policy for origins that return Cache-Control headers. Query strings are not included in the cache key.",
                none("QueryString"),
            ),
            origin_controlled(
                "4cc15a8a-d715-48a4-82b8-cc0b614638fe",
                "Managed-UseOriginCacheControlHeaders-QueryStrings",
                "Policy for origins that return Cache-Control headers and serve different content based on query strings.",
                json!({ "QueryStringBehavior": "all" }),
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
            origin_request(
                "33f36d7e-f396-46d9-90e0-52428a34d9dc",
                "Managed-AllViewerAndCloudFrontHeaders-2022-06",
                "Policy to forward all parameters in viewer requests and all CloudFront headers that were released through June 2022",
                whitelist("Header", "allViewerAndWhitelistCloudFront", &CLOUDFRONT_HEADERS),
                true,
            ),
            origin_request(
                "59781a5b-3903-41f3-afcb-af62929ccde1",
                "Managed-CORS-CustomOrigin",
                "Policy that includes the header that enables cross-origin resource sharing (CORS) requests when the origin is a custom origin",
                whitelist("Header", "whitelist", &["origin"]),
                false,
            ),
            origin_request(
                "bf0718e1-ba1e-49d1-88b1-f726733018ae",
                "Managed-HostHeaderOnly",
                "Policy to forward only the Host header to the origin",
                whitelist("Header", "whitelist", &["host"]),
                false,
            ),
            origin_request(
                "acba4595-bd28-49b8-b9fe-13317c0390fa",
                "Managed-UserAgentRefererHeaders",
                "Policy to forward user-agent and referer headers to origin",
                whitelist("Header", "whitelist", &["user-agent", "referer"]),
                false,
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
            response_headers(
                "e61eb60c-9c35-4d20-a928-2b84e02af89c",
                "Managed-CORS-and-SecurityHeadersPolicy",
                "Allows all origins for simple CORS requests and adds security headers",
                with_security(cors(false)),
            ),
            response_headers(
                "eaab4381-ed33-4a86-88ca-d9558dc6cd63",
                "Managed-CORS-with-preflight-and-SecurityHeadersPolicy",
                "Allows all origins for CORS requests, including preflight requests, and adds security headers",
                with_security(cors(true)),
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
