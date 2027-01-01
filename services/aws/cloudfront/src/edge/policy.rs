//! Response headers policies.

use super::config::{list, number, strings, text, truthy};
use super::http::{Req, Resp};
use serde_json::Value;

fn put(resp: &mut Resp, name: &str, value: &str, replace: bool) {
    let name = name.to_ascii_lowercase();
    if replace || resp.headers.get(&name).is_none() {
        resp.headers.set(&name, value);
    }
}

fn security(resp: &mut Resp, c: &Value) {
    let mut add = |section: &str, name: &str, value: Option<String>| {
        let s = &c[section];
        if let (false, Some(v)) = (s.is_null(), value) {
            put(resp, name, &v, truthy(&s["Override"]));
        }
    };
    let xss = &c["XSSProtection"];
    add(
        "XSSProtection",
        "x-xss-protection",
        Some({
            let mut v = if truthy(&xss["Protection"]) { "1" } else { "0" }.to_string();
            if truthy(&xss["ModeBlock"]) {
                v.push_str("; mode=block");
            }
            if !text(xss, "ReportUri").is_empty() {
                v.push_str(&format!("; report={}", text(xss, "ReportUri")));
            }
            v
        }),
    );
    let of = |section: &str, field: &str| Some(text(&c[section], field).to_string());
    add(
        "FrameOptions",
        "x-frame-options",
        of("FrameOptions", "FrameOption"),
    );
    add(
        "ReferrerPolicy",
        "referrer-policy",
        of("ReferrerPolicy", "ReferrerPolicy"),
    );
    add(
        "ContentSecurityPolicy",
        "content-security-policy",
        of("ContentSecurityPolicy", "ContentSecurityPolicy"),
    );
    add(
        "ContentTypeOptions",
        "x-content-type-options",
        Some("nosniff".into()),
    );
    let sts = &c["StrictTransportSecurity"];
    add(
        "StrictTransportSecurity",
        "strict-transport-security",
        Some({
            let mut v = format!(
                "max-age={}",
                number(&sts["AccessControlMaxAgeSec"]).unwrap_or(0)
            );
            if truthy(&sts["IncludeSubdomains"]) {
                v.push_str("; includeSubDomains");
            }
            if truthy(&sts["Preload"]) {
                v.push_str("; preload");
            }
            v
        }),
    );
}

fn cors(resp: &mut Resp, req: &Req, c: &Value) {
    let Some(origin) = req.headers.get("origin") else {
        return;
    };
    let allowed = strings(c, "AccessControlAllowOrigins", "Origin");
    let credentials = truthy(&c["AccessControlAllowCredentials"]);
    let any = allowed.iter().any(|o| o == "*");
    if !any && !allowed.iter().any(|o| super::http::glob(o, origin)) {
        return;
    }
    let replace = truthy(&c["OriginOverride"]);
    let value = if any && !credentials { "*" } else { origin };
    put(resp, "access-control-allow-origin", value, replace);
    if credentials {
        put(resp, "access-control-allow-credentials", "true", replace);
    }
    let mut join = |name: &str, key: &str, item: &str| {
        let v = strings(c, key, item).join(", ");
        if !v.is_empty() {
            put(resp, name, &v, replace);
        }
    };
    if req.method == "OPTIONS" {
        join(
            "access-control-allow-methods",
            "AccessControlAllowMethods",
            "Method",
        );
        join(
            "access-control-allow-headers",
            "AccessControlAllowHeaders",
            "Header",
        );
        if let Some(age) = number(&c["AccessControlMaxAgeSec"]) {
            put(resp, "access-control-max-age", &age.to_string(), replace);
        }
    } else {
        join(
            "access-control-expose-headers",
            "AccessControlExposeHeaders",
            "Header",
        );
    }
}

/// `policy` is a `ResponseHeadersPolicyConfig`.
pub(crate) fn apply(policy: &Value, req: &Req, resp: &mut Resp) {
    for h in list(
        policy,
        "RemoveHeadersConfig",
        "ResponseHeadersPolicyRemoveHeader",
    ) {
        resp.headers
            .remove(&text(&h, "Header").to_ascii_lowercase());
    }
    if !policy["CorsConfig"].is_null() {
        cors(resp, req, &policy["CorsConfig"]);
    }
    if !policy["SecurityHeadersConfig"].is_null() {
        security(resp, &policy["SecurityHeadersConfig"]);
    }
    for h in list(
        policy,
        "CustomHeadersConfig",
        "ResponseHeadersPolicyCustomHeader",
    ) {
        put(
            resp,
            text(&h, "Header"),
            text(&h, "Value"),
            truthy(&h["Override"]),
        );
    }
}
