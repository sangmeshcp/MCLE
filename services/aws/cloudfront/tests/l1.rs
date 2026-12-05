#![allow(clippy::unwrap_used, clippy::expect_used)]

// verifies(L1): aws/cloudfront: CreateDistribution, GetDistributionConfig, ListDistributions, TagResource, UntagResource, CreateInvalidation, GetInvalidation, ListInvalidations
// verifies(L1): aws/cloudfront: GetCachePolicyConfig, UpdateCachePolicy, ListOriginRequestPolicies, GetOriginRequestPolicyConfig, UpdateOriginRequestPolicy, ListResponseHeadersPolicies, GetResponseHeadersPolicyConfig, UpdateResponseHeadersPolicy
// verifies(L1): aws/cloudfront: GetOriginAccessControlConfig, UpdateOriginAccessControl, ListOriginAccessControls, GetCloudFrontOriginAccessIdentityConfig, UpdateCloudFrontOriginAccessIdentity, ListCloudFrontOriginAccessIdentities
// verifies(L1): aws/cloudfront: UpdateFunction, ListFunctions

use mcle_testkit::{TestResponse, TestServer};

const AUTH: &str = "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20260101/us-east-1/cloudfront/aws4_request, SignedHeaders=host, Signature=x";
const API: &str = "/2020-05-31";

async fn server() -> TestServer {
    TestServer::start(|host| {
        let a = mcle_cloud_aws::adapter(host);
        (vec![mcle_svc_aws_cloudfront::facade(host, &*a)], vec![a])
    })
    .await
}

async fn call(
    s: &TestServer,
    method: &str,
    path: &str,
    if_match: Option<&str>,
    body: &str,
) -> TestResponse {
    let mut h = vec![("authorization", AUTH), ("content-type", "application/xml")];
    if let Some(e) = if_match {
        h.push(("if-match", e));
    }
    s.request(
        method,
        &format!("{API}{path}"),
        &h,
        body.as_bytes().to_vec(),
    )
    .await
}

fn text(r: &TestResponse) -> String {
    String::from_utf8_lossy(&r.body).into_owned()
}

fn header<'a>(r: &'a TestResponse, name: &str) -> &'a str {
    r.headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
        .unwrap()
}

fn location_id(r: &TestResponse) -> String {
    header(r, "location")
        .rsplit('/')
        .next()
        .unwrap()
        .to_string()
}

fn element<'a>(xml: &'a str, tag: &str) -> &'a str {
    let open = format!("<{tag}>");
    let start = xml.find(&open).unwrap() + open.len();
    let end = start + xml[start..].find(&format!("</{tag}>")).unwrap();
    &xml[start..end]
}

fn distribution(caller: &str, enabled: bool) -> String {
    format!(
        "<DistributionConfig xmlns=\"http://cloudfront.amazonaws.com/doc/2020-05-31/\">\
         <CallerReference>{caller}</CallerReference><Comment>c</Comment><Enabled>{enabled}</Enabled>\
         <Origins><Quantity>1</Quantity><Items><Origin><Id>o</Id><DomainName>example.com</DomainName>\
         <CustomOriginConfig><HTTPPort>80</HTTPPort><HTTPSPort>443</HTTPSPort><OriginProtocolPolicy>https-only</OriginProtocolPolicy></CustomOriginConfig>\
         </Origin></Items></Origins>\
         <DefaultCacheBehavior><TargetOriginId>o</TargetOriginId><ViewerProtocolPolicy>allow-all</ViewerProtocolPolicy>\
         <CachePolicyId>658327ea-f89d-4fab-a63d-7e88639e58f6</CachePolicyId></DefaultCacheBehavior>\
         </DistributionConfig>"
    )
}

#[tokio::test]
async fn distribution_lifecycle() {
    let s = server().await;
    let r = call(&s, "POST", "/distribution", None, &distribution("r1", true)).await;
    assert_eq!(r.status, 201, "{}", text(&r));
    let body = text(&r);
    let id = location_id(&r);
    let arn = element(&body, "ARN").to_string();
    assert!(body.contains("<OriginGroups><Quantity>0</Quantity></OriginGroups>"));
    assert!(body.contains("<RestrictionType>none</RestrictionType>"));

    let dup = call(&s, "POST", "/distribution", None, &distribution("r1", true)).await;
    assert_eq!(dup.status, 409);

    let cfg = call(&s, "GET", &format!("/distribution/{id}/config"), None, "").await;
    assert_eq!(cfg.status, 200);
    let etag = header(&cfg, "etag").to_string();
    assert!(text(&cfg).starts_with("<?xml") || text(&cfg).contains("<DistributionConfig"));

    let list = text(&call(&s, "GET", "/distribution", None, "").await);
    assert!(list.contains(&format!("<Id>{id}</Id>")));

    let tag = "<Tags><Items><Tag><Key>a</Key><Value>1</Value></Tag><Tag><Key>b</Key><Value>2</Value></Tag></Items></Tags>";
    let path = format!("/tagging?Operation=Tag&Resource={}", urlencode(&arn));
    assert_eq!(call(&s, "POST", &path, None, tag).await.status, 204);
    let untag = "<TagKeys><Items><Key>a</Key></Items></TagKeys>";
    let path = format!("/tagging?Operation=Untag&Resource={}", urlencode(&arn));
    assert_eq!(call(&s, "POST", &path, None, untag).await.status, 204);
    let tags = text(
        &call(
            &s,
            "GET",
            &format!("/tagging?Resource={}", urlencode(&arn)),
            None,
            "",
        )
        .await,
    );
    assert!(
        tags.contains("<Key>b</Key>") && !tags.contains("<Key>a</Key>"),
        "{tags}"
    );

    let batch = "<InvalidationBatch><Paths><Quantity>1</Quantity><Items><Path>/*</Path></Items></Paths><CallerReference>i1</CallerReference></InvalidationBatch>";
    let inv = call(
        &s,
        "POST",
        &format!("/distribution/{id}/invalidation"),
        None,
        batch,
    )
    .await;
    assert_eq!(inv.status, 201, "{}", text(&inv));
    let inv_id = location_id(&inv);
    let got = text(
        &call(
            &s,
            "GET",
            &format!("/distribution/{id}/invalidation/{inv_id}"),
            None,
            "",
        )
        .await,
    );
    assert!(got.contains("<Status>Completed</Status>"));
    let invs = text(
        &call(
            &s,
            "GET",
            &format!("/distribution/{id}/invalidation"),
            None,
            "",
        )
        .await,
    );
    assert!(invs.contains(&inv_id));

    let del = call(
        &s,
        "DELETE",
        &format!("/distribution/{id}"),
        Some(&etag),
        "",
    )
    .await;
    assert_eq!(del.status, 409);
    let stale = call(
        &s,
        "PUT",
        &format!("/distribution/{id}/config"),
        Some("bogus"),
        &distribution("r1", false),
    )
    .await;
    assert_eq!(stale.status, 412);
    let upd = call(
        &s,
        "PUT",
        &format!("/distribution/{id}/config"),
        Some(&etag),
        &distribution("r1", false),
    )
    .await;
    assert_eq!(upd.status, 200, "{}", text(&upd));
    let etag = header(&upd, "etag").to_string();
    let del = call(
        &s,
        "DELETE",
        &format!("/distribution/{id}"),
        Some(&etag),
        "",
    )
    .await;
    assert_eq!(del.status, 204);
    assert_eq!(
        call(&s, "GET", &format!("/distribution/{id}"), None, "")
            .await
            .status,
        404
    );
}

fn urlencode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

async fn update_cycle(
    s: &TestServer,
    ty: &str,
    root: &str,
    create: &str,
    update: &str,
    check: &str,
) {
    let r = call(s, "POST", &format!("/{ty}"), None, create).await;
    assert_eq!(r.status, 201, "{ty}: {}", text(&r));
    let id = location_id(&r);
    let etag = header(&r, "etag").to_string();
    let suffix = if ty.starts_with("origin-access") {
        "/config"
    } else {
        ""
    };
    let cfg = call(s, "GET", &format!("/{ty}/{id}/config"), None, "").await;
    assert_eq!(cfg.status, 200, "{ty}");
    assert!(
        text(&cfg).contains(&format!("<{root}")),
        "{ty}: {}",
        text(&cfg)
    );
    assert_eq!(
        call(s, "PUT", &format!("/{ty}/{id}{suffix}"), None, update)
            .await
            .status,
        400,
        "{ty}"
    );
    let u = call(
        s,
        "PUT",
        &format!("/{ty}/{id}{suffix}"),
        Some(&etag),
        update,
    )
    .await;
    assert_eq!(u.status, 200, "{ty}: {}", text(&u));
    let got = text(&call(s, "GET", &format!("/{ty}/{id}/config"), None, "").await);
    assert!(got.contains(check), "{ty}: {got}");
    let list = text(&call(s, "GET", &format!("/{ty}"), None, "").await);
    assert!(list.contains(&id), "{ty}: {list}");
    let etag = header(&u, "etag").to_string();
    assert_eq!(
        call(s, "DELETE", &format!("/{ty}/{id}"), Some(&etag), "")
            .await
            .status,
        204,
        "{ty}"
    );
}

fn cache_policy(comment: &str) -> String {
    format!(
        "<CachePolicyConfig><Name>p1</Name><Comment>{comment}</Comment><MinTTL>1</MinTTL>\
         <ParametersInCacheKeyAndForwardedToOrigin><EnableAcceptEncodingGzip>true</EnableAcceptEncodingGzip>\
         <HeadersConfig><HeaderBehavior>none</HeaderBehavior></HeadersConfig>\
         <CookiesConfig><CookieBehavior>none</CookieBehavior></CookiesConfig>\
         <QueryStringsConfig><QueryStringBehavior>none</QueryStringBehavior></QueryStringsConfig>\
         </ParametersInCacheKeyAndForwardedToOrigin></CachePolicyConfig>"
    )
}

fn origin_request_policy(comment: &str) -> String {
    format!(
        "<OriginRequestPolicyConfig><Name>o1</Name><Comment>{comment}</Comment>\
         <HeadersConfig><HeaderBehavior>none</HeaderBehavior></HeadersConfig>\
         <CookiesConfig><CookieBehavior>none</CookieBehavior></CookiesConfig>\
         <QueryStringsConfig><QueryStringBehavior>all</QueryStringBehavior></QueryStringsConfig>\
         </OriginRequestPolicyConfig>"
    )
}

#[tokio::test]
async fn policies_and_access_update() {
    let s = server().await;
    update_cycle(
        &s,
        "cache-policy",
        "CachePolicyConfig",
        &cache_policy("one"),
        &cache_policy("two"),
        "<Comment>two</Comment>",
    )
    .await;
    update_cycle(
        &s,
        "origin-request-policy",
        "OriginRequestPolicyConfig",
        &origin_request_policy("one"),
        &origin_request_policy("two"),
        "<Comment>two</Comment>",
    )
    .await;
    let rhp = |c: &str| {
        format!(
            "<ResponseHeadersPolicyConfig><Name>h1</Name><Comment>{c}</Comment>\
             <CustomHeadersConfig><Quantity>1</Quantity><Items><ResponseHeadersPolicyCustomHeader>\
             <Header>X-A</Header><Value>1</Value><Override>true</Override></ResponseHeadersPolicyCustomHeader></Items>\
             </CustomHeadersConfig></ResponseHeadersPolicyConfig>"
        )
    };
    update_cycle(
        &s,
        "response-headers-policy",
        "ResponseHeadersPolicyConfig",
        &rhp("one"),
        &rhp("two"),
        "<Comment>two</Comment>",
    )
    .await;
    let oac = |d: &str| {
        format!(
            "<OriginAccessControlConfig><Name>a1</Name><Description>{d}</Description>\
             <SigningProtocol>sigv4</SigningProtocol><SigningBehavior>always</SigningBehavior>\
             <OriginAccessControlOriginType>s3</OriginAccessControlOriginType></OriginAccessControlConfig>"
        )
    };
    update_cycle(
        &s,
        "origin-access-control",
        "OriginAccessControlConfig",
        &oac("one"),
        &oac("two"),
        "<Description>two</Description>",
    )
    .await;
    let oai = |c: &str| {
        format!(
            "<CloudFrontOriginAccessIdentityConfig><CallerReference>x</CallerReference><Comment>{c}</Comment></CloudFrontOriginAccessIdentityConfig>"
        )
    };
    update_cycle(
        &s,
        "origin-access-identity/cloudfront",
        "CloudFrontOriginAccessIdentityConfig",
        &oai("one"),
        &oai("two"),
        "<Comment>two</Comment>",
    )
    .await;

    let managed = text(&call(&s, "GET", "/cache-policy?Type=managed", None, "").await);
    assert!(managed.contains("Managed-CachingOptimized"));
    assert!(!managed.contains("<Name>p1</Name>"));
}

#[tokio::test]
async fn function_update_and_list() {
    let s = server().await;
    let create = "<CreateFunctionRequest><Name>f1</Name><FunctionConfig><Comment>c</Comment><Runtime>cloudfront-js-2.0</Runtime></FunctionConfig><FunctionCode>Zm9v</FunctionCode></CreateFunctionRequest>";
    let r = call(&s, "POST", "/function", None, create).await;
    assert_eq!(r.status, 201, "{}", text(&r));
    let etag = header(&r, "etag").to_string();
    let update = "<UpdateFunctionRequest><FunctionConfig><Comment>c2</Comment><Runtime>cloudfront-js-2.0</Runtime></FunctionConfig><FunctionCode>YmFy</FunctionCode></UpdateFunctionRequest>";
    let u = call(&s, "PUT", "/function/f1", Some(&etag), update).await;
    assert_eq!(u.status, 200, "{}", text(&u));
    let code = call(&s, "GET", "/function/f1", None, "").await;
    assert_eq!(&code.body[..], b"bar");
    let list = text(&call(&s, "GET", "/function", None, "").await);
    assert!(
        list.contains("<Name>f1</Name>") && list.contains("<Comment>c2</Comment>"),
        "{list}"
    );
}
