#![allow(clippy::unwrap_used, clippy::expect_used)]

// verifies(L1): aws/wafv2: CreateIPSet, GetIPSet, UpdateIPSet, DeleteIPSet, ListIPSets, CreateWebACL, GetWebACL, UpdateWebACL, DeleteWebACL, ListWebACLs, CreateRegexPatternSet, GetRegexPatternSet, UpdateRegexPatternSet, DeleteRegexPatternSet, ListRegexPatternSets, CreateRuleGroup, GetRuleGroup, UpdateRuleGroup, DeleteRuleGroup, ListRuleGroups, TagResource, UntagResource, ListTagsForResource, AssociateWebACL, DisassociateWebACL, GetWebACLForResource, PutLoggingConfiguration, GetLoggingConfiguration, DeleteLoggingConfiguration, CheckCapacity

use mcle_testkit::{TestResponse, TestServer};
use serde_json::{json, Value};

async fn server() -> TestServer {
    TestServer::start(|host| {
        let a = mcle_cloud_aws::adapter(host);
        (vec![mcle_svc_aws_wafv2::facade(host, &*a)], vec![a])
    })
    .await
}

async fn call(s: &TestServer, op: &str, body: Value) -> TestResponse {
    let target = format!("AWSWAF_20190729.{op}");
    let h = [
        ("x-amz-target", target.as_str()),
        ("content-type", "application/x-amz-json-1.1"),
    ];
    s.request("POST", "/", &h, body.to_string()).await
}

fn visibility(name: &str) -> Value {
    json!({"CloudWatchMetricsEnabled": false, "MetricName": name, "SampledRequestsEnabled": false})
}

#[tokio::test]
async fn lock_tokens_guard_every_change() {
    let s = server().await;
    let r = call(
        &s,
        "CreateIPSet",
        json!({"Name": "ips", "Scope": "REGIONAL", "IPAddressVersion": "IPV4", "Addresses": ["192.0.2.0/24"], "Tags": [{"Key": "a", "Value": "1"}]}),
    )
    .await;
    assert_eq!(r.status, 200);
    let sum = r.json()["Summary"].clone();
    let id = sum["Id"].as_str().unwrap().to_string();
    let arn = sum["ARN"].as_str().unwrap().to_string();
    assert_eq!(
        arn,
        format!("arn:aws:wafv2:us-east-1:000000000000:regional/ipset/ips/{id}")
    );

    let dup = call(
        &s,
        "CreateIPSet",
        json!({"Name": "ips", "Scope": "REGIONAL", "IPAddressVersion": "IPV4", "Addresses": []}),
    )
    .await;
    assert_eq!(dup.status, 400);
    assert_eq!(dup.json()["__type"], "WAFDuplicateItemException");
    let other = call(
        &s,
        "CreateIPSet",
        json!({"Name": "ips", "Scope": "CLOUDFRONT", "IPAddressVersion": "IPV4", "Addresses": []}),
    )
    .await;
    assert!(other.json()["Summary"]["ARN"]
        .as_str()
        .unwrap()
        .contains(":global/ipset/ips/"));

    let key = json!({"Name": "ips", "Scope": "REGIONAL", "Id": id});
    let got = call(&s, "GetIPSet", key.clone()).await.json();
    let token = got["LockToken"].clone();
    assert_eq!(got["IPSet"]["Addresses"], json!(["192.0.2.0/24"]));
    assert!(got["IPSet"].get("Tags").is_none());

    let mut upd = key.clone();
    upd["Addresses"] = json!(["198.51.100.0/24"]);
    upd["LockToken"] = json!("stale");
    let r = call(&s, "UpdateIPSet", upd.clone()).await;
    assert_eq!(r.json()["__type"], "WAFOptimisticLockException");
    upd["LockToken"] = token.clone();
    let next = call(&s, "UpdateIPSet", upd.clone()).await.json()["NextLockToken"].clone();
    assert_ne!(next, token);
    assert_eq!(
        call(&s, "UpdateIPSet", upd).await.json()["__type"],
        "WAFOptimisticLockException"
    );
    let got = call(&s, "GetIPSet", key.clone()).await.json();
    assert_eq!(got["IPSet"]["Addresses"], json!(["198.51.100.0/24"]));
    assert_eq!(got["LockToken"], next);

    call(
        &s,
        "TagResource",
        json!({"ResourceARN": arn, "Tags": [{"Key": "b", "Value": "2"}]}),
    )
    .await;
    call(
        &s,
        "UntagResource",
        json!({"ResourceARN": arn, "TagKeys": ["a"]}),
    )
    .await;
    let t = call(&s, "ListTagsForResource", json!({"ResourceARN": arn}))
        .await
        .json();
    assert_eq!(
        t["TagInfoForResource"]["TagList"],
        json!([{"Key": "b", "Value": "2"}])
    );

    let l = call(&s, "ListIPSets", json!({"Scope": "REGIONAL"}))
        .await
        .json();
    assert_eq!(l["IPSets"].as_array().unwrap().len(), 1);

    let mut del = key.clone();
    del["LockToken"] = next;
    assert_eq!(call(&s, "DeleteIPSet", del).await.status, 200);
    assert_eq!(
        call(&s, "GetIPSet", key).await.json()["__type"],
        "WAFNonexistentItemException"
    );
}

#[tokio::test]
async fn web_acls_rule_groups_and_pattern_sets() {
    let s = server().await;
    let rule = json!({"Name": "r1", "Priority": 1, "Action": {"Block": {}}, "Statement": {"ByteMatchStatement": {"SearchString": "L2FkbWlu", "FieldToMatch": {"UriPath": {}}, "TextTransformations": [{"Priority": 0, "Type": "NONE"}], "PositionalConstraint": "STARTS_WITH"}}, "VisibilityConfig": visibility("r1")});
    let acl = call(
        &s,
        "CreateWebACL",
        json!({"Name": "acl", "Scope": "REGIONAL", "DefaultAction": {"Allow": {}}, "Rules": [rule], "VisibilityConfig": visibility("acl")}),
    )
    .await
    .json()["Summary"]
        .clone();
    let key = json!({"Name": "acl", "Scope": "REGIONAL", "Id": acl["Id"]});
    let got = call(&s, "GetWebACL", key.clone()).await.json();
    assert_eq!(got["WebACL"]["Capacity"], 1);
    assert_eq!(
        got["WebACL"]["LabelNamespace"],
        "awswaf:000000000000:webacl:acl:"
    );
    let mut upd = key.clone();
    upd["LockToken"] = got["LockToken"].clone();
    upd["DefaultAction"] = json!({"Block": {}});
    upd["VisibilityConfig"] = visibility("acl");
    let next = call(&s, "UpdateWebACL", upd).await.json()["NextLockToken"].clone();
    let got = call(&s, "GetWebACL", key.clone()).await.json();
    assert_eq!(got["WebACL"]["DefaultAction"], json!({"Block": {}}));
    assert_eq!(got["WebACL"]["Rules"], json!([]));
    assert_eq!(
        call(&s, "ListWebACLs", json!({"Scope": "REGIONAL"}))
            .await
            .json()["WebACLs"][0]["Name"],
        "acl"
    );

    let alb = "arn:aws:elasticloadbalancing:us-east-1:000000000000:loadbalancer/app/lb/1";
    assert_eq!(
        call(
            &s,
            "AssociateWebACL",
            json!({"WebACLArn": acl["ARN"], "ResourceArn": alb})
        )
        .await
        .status,
        200
    );
    let f = call(&s, "GetWebACLForResource", json!({"ResourceArn": alb}))
        .await
        .json();
    assert_eq!(f["WebACL"]["Name"], "acl");
    let mut del = key.clone();
    del["LockToken"] = next.clone();
    assert_eq!(
        call(&s, "DeleteWebACL", del.clone()).await.json()["__type"],
        "WAFAssociatedItemException"
    );
    call(&s, "DisassociateWebACL", json!({"ResourceArn": alb})).await;
    assert!(
        call(&s, "GetWebACLForResource", json!({"ResourceArn": alb}))
            .await
            .json()
            .get("WebACL")
            .is_none()
    );

    let log = json!({"ResourceArn": acl["ARN"], "LogDestinationConfigs": ["arn:aws:logs:us-east-1:000000000000:log-group:aws-waf-logs-x"]});
    let put = call(
        &s,
        "PutLoggingConfiguration",
        json!({"LoggingConfiguration": log}),
    )
    .await
    .json();
    assert_eq!(put["LoggingConfiguration"]["LogType"], "WAF_LOGS");
    let got = call(
        &s,
        "GetLoggingConfiguration",
        json!({"ResourceArn": acl["ARN"]}),
    )
    .await
    .json();
    assert_eq!(
        got["LoggingConfiguration"]["LogDestinationConfigs"],
        log["LogDestinationConfigs"]
    );
    call(
        &s,
        "DeleteLoggingConfiguration",
        json!({"ResourceArn": acl["ARN"]}),
    )
    .await;
    let r = call(
        &s,
        "GetLoggingConfiguration",
        json!({"ResourceArn": acl["ARN"]}),
    )
    .await;
    assert_eq!(r.json()["__type"], "WAFNonexistentItemException");
    assert_eq!(call(&s, "DeleteWebACL", del).await.status, 200);

    let rg = call(
        &s,
        "CreateRuleGroup",
        json!({"Name": "rg", "Scope": "REGIONAL", "Capacity": 10, "Rules": [], "VisibilityConfig": visibility("rg")}),
    )
    .await
    .json()["Summary"]
        .clone();
    let key = json!({"Name": "rg", "Scope": "REGIONAL", "Id": rg["Id"]});
    let got = call(&s, "GetRuleGroup", key.clone()).await.json();
    assert_eq!(got["RuleGroup"]["Capacity"], 10);
    let mut upd = key.clone();
    upd["LockToken"] = got["LockToken"].clone();
    upd["VisibilityConfig"] = visibility("rg2");
    let next = call(&s, "UpdateRuleGroup", upd).await.json()["NextLockToken"].clone();
    assert_eq!(
        call(&s, "GetRuleGroup", key.clone()).await.json()["RuleGroup"]["Capacity"],
        10
    );
    assert_eq!(
        call(&s, "ListRuleGroups", json!({"Scope": "REGIONAL"}))
            .await
            .json()["RuleGroups"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let mut del = key;
    del["LockToken"] = next;
    assert_eq!(call(&s, "DeleteRuleGroup", del).await.status, 200);

    let ps = call(
        &s,
        "CreateRegexPatternSet",
        json!({"Name": "ps", "Scope": "REGIONAL", "RegularExpressionList": [{"RegexString": "^a"}]}),
    )
    .await
    .json()["Summary"]
        .clone();
    let key = json!({"Name": "ps", "Scope": "REGIONAL", "Id": ps["Id"]});
    let got = call(&s, "GetRegexPatternSet", key.clone()).await.json();
    let mut upd = key.clone();
    upd["LockToken"] = got["LockToken"].clone();
    upd["RegularExpressionList"] = json!([{"RegexString": "^b"}]);
    let next = call(&s, "UpdateRegexPatternSet", upd).await.json()["NextLockToken"].clone();
    let got = call(&s, "GetRegexPatternSet", key.clone()).await.json();
    assert_eq!(
        got["RegexPatternSet"]["RegularExpressionList"],
        json!([{"RegexString": "^b"}])
    );
    assert_eq!(
        call(&s, "ListRegexPatternSets", json!({"Scope": "REGIONAL"}))
            .await
            .json()["RegexPatternSets"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let mut del = key;
    del["LockToken"] = next;
    assert_eq!(call(&s, "DeleteRegexPatternSet", del).await.status, 200);

    let c = call(
        &s,
        "CheckCapacity",
        json!({"Scope": "REGIONAL", "Rules": [{"Name": "a"}, {"Name": "b"}]}),
    )
    .await
    .json();
    assert_eq!(c["Capacity"], 2);
}
