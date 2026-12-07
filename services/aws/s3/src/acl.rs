use mcle_sdk::OpInput;
use serde_json::{json, Value};

const OWNER_ID: &str = "75aa57f09aa0c8caeab4f8c24e99d10f8e7faeebf76c078efc7c6caea54ba06a";
const OWNER_NAME: &str = "mcle";
const GROUPS: &str = "http://acs.amazonaws.com/groups/";
const HEADER_GRANTS: [(&str, &str); 5] = [
    ("x-amz-grant-full-control", "FULL_CONTROL"),
    ("x-amz-grant-read", "READ"),
    ("x-amz-grant-write", "WRITE"),
    ("x-amz-grant-read-acp", "READ_ACP"),
    ("x-amz-grant-write-acp", "WRITE_ACP"),
];

fn owner() -> Value {
    json!({"ID": OWNER_ID, "DisplayName": OWNER_NAME})
}

/// The XML reader drops attributes, so the grantee type is restored from the member it carries.
fn grantee(mut g: Value) -> Value {
    let ty = if g.get("URI").is_some() {
        "Group"
    } else if g.get("EmailAddress").is_some() {
        "AmazonCustomerByEmail"
    } else {
        "CanonicalUser"
    };
    if ty == "CanonicalUser" && g["ID"].as_str() == Some(OWNER_ID) {
        g["DisplayName"] = json!(OWNER_NAME);
    }
    g["@xmlns:xsi"] = json!("http://www.w3.org/2001/XMLSchema-instance");
    g["@xsi:type"] = json!(ty);
    g
}

fn grant(g: Value, permission: &str) -> Value {
    json!({"Grantee": grantee(g), "Permission": permission})
}

fn canned(name: &str) -> Vec<Value> {
    let mut grants = vec![grant(json!({"ID": OWNER_ID}), "FULL_CONTROL")];
    let group = |g: &str| json!({ "URI": format!("{GROUPS}{g}") });
    match name {
        "public-read" => grants.push(grant(group("global/AllUsers"), "READ")),
        "public-read-write" => {
            grants.push(grant(group("global/AllUsers"), "READ"));
            grants.push(grant(group("global/AllUsers"), "WRITE"));
        }
        "authenticated-read" => grants.push(grant(group("global/AuthenticatedUsers"), "READ")),
        "log-delivery-write" => {
            grants.push(grant(group("s3/LogDelivery"), "WRITE"));
            grants.push(grant(group("s3/LogDelivery"), "READ_ACP"));
        }
        _ => {}
    }
    grants
}

/// `x-amz-grant-*` values: comma-separated `id="…"`, `uri="…"` or `emailAddress="…"`.
fn header_grants(input: &OpInput) -> Vec<Value> {
    let mut grants = Vec::new();
    for (header, permission) in HEADER_GRANTS {
        let Some(v) = input.header(header) else {
            continue;
        };
        for part in v.split(',') {
            let Some((k, val)) = part.trim().split_once('=') else {
                continue;
            };
            let val = val.trim().trim_matches('"');
            let key = match k.trim() {
                "id" => "ID",
                "uri" => "URI",
                "emailAddress" => "EmailAddress",
                _ => continue,
            };
            grants.push(grant(json!({ key: val }), permission));
        }
    }
    grants
}

/// The bucket ACL a PutBucketAcl request sets: a canned ACL, grant headers, or the body's policy.
pub fn policy(input: &OpInput, body: Option<&Value>) -> Value {
    let grants = if let Some(name) = input.header("x-amz-acl") {
        canned(name)
    } else {
        let from_headers = header_grants(input);
        if !from_headers.is_empty() {
            from_headers
        } else {
            let list = body
                .map(|p| &p["AccessControlList"]["Grant"])
                .cloned()
                .unwrap_or(Value::Null);
            let list = match list {
                Value::Array(a) => a,
                Value::Null => Vec::new(),
                one => vec![one],
            };
            list.into_iter()
                .map(|mut g| {
                    g["Grantee"] = grantee(g["Grantee"].take());
                    g
                })
                .collect()
        }
    };
    let owner = body
        .and_then(|p| p.get("Owner"))
        .filter(|o| o.get("ID").is_some())
        .map(|o| {
            let mut o = o.clone();
            if o["ID"].as_str() == Some(OWNER_ID) {
                o["DisplayName"] = json!(OWNER_NAME);
            }
            o
        })
        .unwrap_or_else(owner);
    json!({"Owner": owner, "AccessControlList": {"Grant": grants}})
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(headers: &[(&str, &str)]) -> OpInput {
        OpInput {
            headers: headers
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            ..Default::default()
        }
    }

    // verifies(L1): aws/s3: PutBucketAcl
    #[test]
    fn canned_headers_and_body_grants() {
        let p = policy(&input(&[("x-amz-acl", "log-delivery-write")]), None);
        let g = p["AccessControlList"]["Grant"].as_array().unwrap();
        assert_eq!(g.len(), 3);
        assert_eq!(g[1]["Grantee"]["@xsi:type"], "Group");
        assert_eq!(g[2]["Permission"], "READ_ACP");

        let p = policy(
            &input(&[(
                "x-amz-grant-read",
                "uri=\"http://acs.amazonaws.com/groups/global/AllUsers\", id=\"abc\"",
            )]),
            None,
        );
        let g = p["AccessControlList"]["Grant"].as_array().unwrap();
        assert_eq!(
            g[1]["Grantee"],
            json!({"ID": "abc", "@xmlns:xsi": "http://www.w3.org/2001/XMLSchema-instance", "@xsi:type": "CanonicalUser"})
        );

        let body = json!({"Owner": {"ID": OWNER_ID}, "AccessControlList": {"Grant": {"Grantee": {"EmailAddress": "a@b.c"}, "Permission": "READ"}}});
        let p = policy(&input(&[]), Some(&body));
        assert_eq!(p["Owner"]["DisplayName"], OWNER_NAME);
        assert_eq!(
            p["AccessControlList"]["Grant"][0]["Grantee"]["@xsi:type"],
            "AmazonCustomerByEmail"
        );
    }
}
