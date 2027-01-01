# verifies(L2): aws/cloudfront: ViewerGetRoot, ViewerGetPath, ViewerHeadRoot, ViewerHeadPath, ViewerPostRoot, ViewerPostPath
# verifies(L2): aws/cloudfront: ViewerPutRoot, ViewerPutPath, ViewerPatchRoot, ViewerPatchPath, ViewerDeleteRoot, ViewerDeletePath
# verifies(L2): aws/cloudfront: ViewerOptionsRoot, ViewerOptionsPath
import json
import threading
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

import boto3
import pytest
import requests
from botocore.exceptions import ClientError
from conftest import start

# Managed policies.
CACHING_OPTIMIZED = "658327ea-f89d-4fab-a63d-7e88639e58f6"
CACHING_DISABLED = "4135ea2d-6df8-44a3-9df3-4b5a84be39ad"
ALL_VIEWER_EXCEPT_HOST = "b689b0a8-53d0-40ab-baf2-68738e2966ac"


class Origin(BaseHTTPRequestHandler):
    """Echoes what it was sent; `/status/<n>` answers that status."""

    hits = []

    def answer(self):
        size = int(self.headers.get("content-length") or 0)
        body = self.rfile.read(size).decode()
        path = self.path.split("?")[0]
        status = int(path.rsplit("/", 1)[1]) if "/status/" in path else self.server.status
        seen = {"origin": self.server.label, "path": self.path, "method": self.command, "body": body,
                "headers": {k.lower(): v for k, v in self.headers.items()}}
        type(self).hits.append(seen)
        data = json.dumps(seen).encode()
        self.send_response(status)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(data)))
        if "cached" in path:
            self.send_header("cache-control", "max-age=60")
        self.end_headers()
        if self.command != "HEAD":
            self.wfile.write(data)

    do_GET = do_HEAD = do_POST = do_PUT = do_PATCH = do_DELETE = do_OPTIONS = answer

    def log_message(self, *args):
        pass


def serve(label, status=200):
    server = ThreadingHTTPServer(("127.0.0.1", 0), Origin)
    server.label, server.status = label, status
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return server


@pytest.fixture(scope="module")
def origins():
    ok, down = serve("ok"), serve("down", 503)
    yield {"ok": ok.server_port, "down": down.server_port}
    ok.shutdown()
    down.shutdown()


def client(sandbox, name):
    url, sb = sandbox
    return boto3.client(name, endpoint_url=url, region_name="us-east-1",
                        aws_access_key_id=sb["access_key"], aws_secret_access_key="x")


@pytest.fixture
def cf(sandbox):
    return client(sandbox, "cloudfront")


@pytest.fixture
def s3(sandbox):
    return client(sandbox, "s3")


def many(name, items):
    return {"Quantity": len(items), name: items} if name else {"Quantity": len(items), "Items": items}


def items(values):
    return {"Quantity": len(values), "Items": values}


def custom(origin_id, port, **kw):
    return {"Id": origin_id, "DomainName": "localhost",
            "CustomOriginConfig": {"HTTPPort": port, "HTTPSPort": 443, "OriginProtocolPolicy": "http-only"}, **kw}


def behaviour(target, **kw):
    methods = kw.pop("methods", ["GET", "HEAD"])
    b = {"TargetOriginId": target, "ViewerProtocolPolicy": "allow-all",
         "AllowedMethods": {**items(methods), "CachedMethods": items(["GET", "HEAD"])},
         "CachePolicyId": CACHING_OPTIMIZED}
    b.update(kw)
    return b


def distribution(cf, origins, default, behaviours=(), **kw):
    config = {"CallerReference": uuid.uuid4().hex, "Comment": "t", "Enabled": True,
              "Origins": items(origins), "DefaultCacheBehavior": default,
              "CacheBehaviors": items(list(behaviours)), **kw}
    return cf.create_distribution(DistributionConfig=config)["Distribution"]


def get(sandbox, dist, path="/", method="GET", headers=None, **kw):
    url, sb = sandbox
    host = dist if isinstance(dist, str) else dist["DomainName"]
    return requests.request(method, url + path, headers={"Host": host, "x-mcle-sandbox": sb["id"], **(headers or {})},
                            allow_redirects=False, timeout=30, **kw)


def bucket_with(s3, objects):
    name = "site-" + uuid.uuid4().hex[:8]
    s3.create_bucket(Bucket=name)
    for key, body in objects.items():
        s3.put_object(Bucket=name, Key=key, Body=body, ContentType="text/html")
    return name


def s3_origin(bucket, **kw):
    return {"Id": "s3", "DomainName": f"{bucket}.s3.us-east-1.amazonaws.com",
            "S3OriginConfig": {"OriginAccessIdentity": ""}, **kw}


def oac(cf):
    return cf.create_origin_access_control(OriginAccessControlConfig={
        "Name": "oac-" + uuid.uuid4().hex[:8], "SigningProtocol": "sigv4", "SigningBehavior": "always",
        "OriginAccessControlOriginType": "s3"})["OriginAccessControl"]["Id"]


def allow(s3, bucket, principal, condition=None):
    statement = {"Effect": "Allow", "Principal": principal, "Action": "s3:GetObject",
                 "Resource": f"arn:aws:s3:::{bucket}/*"}
    if condition:
        statement["Condition"] = condition
    s3.put_bucket_policy(Bucket=bucket, Policy=json.dumps({"Version": "2012-10-17", "Statement": [statement]}))


SERVICE = {"Service": "cloudfront.amazonaws.com"}


def test_private_bucket_needs_oac_and_policy(sandbox, cf, s3):
    bucket = bucket_with(s3, {"index.html": "<h1>home</h1>", "a b.txt": "spaced"})
    plain = distribution(cf, [s3_origin(bucket)], behaviour("s3"), DefaultRootObject="index.html")
    r = get(sandbox, plain)
    assert r.status_code == 403 and "AccessDenied" in r.text and r.headers["x-cache"] == "Error from cloudfront"

    signed = distribution(cf, [s3_origin(bucket, OriginAccessControlId=oac(cf))], behaviour("s3"),
                          DefaultRootObject="index.html")
    assert get(sandbox, signed).status_code == 403  # no bucket policy yet
    allow(s3, bucket, SERVICE, {"StringEquals": {"AWS:SourceArn": signed["ARN"]}})
    # The refusal is kept for the error caching TTL until invalidated.
    assert get(sandbox, signed, "/index.html").status_code == 403
    cf.create_invalidation(DistributionId=signed["Id"], InvalidationBatch={
        "CallerReference": "1", "Paths": items(["/*"])})
    assert get(sandbox, signed, "/a%20b.txt").text == "spaced"
    r = get(sandbox, signed, "/index.html")
    assert r.text == "<h1>home</h1>" and r.headers["content-type"] == "text/html" and r.headers["etag"]
    assert r.headers["x-cache"] == "Miss from cloudfront"
    assert get(sandbox, signed, "/index.html").headers["x-cache"] == "Hit from cloudfront"
    assert get(sandbox, signed, "/index.html", headers={"if-none-match": r.headers["etag"]}).status_code == 304
    head = get(sandbox, signed, "/index.html", method="HEAD")
    assert head.status_code == 200 and head.text == ""
    assert get(sandbox, signed, "/nothing").status_code == 403  # missing, and no s3:ListBucket

    # The policy names one distribution, so another one with the same control gets nothing.
    other = distribution(cf, [s3_origin(bucket, OriginAccessControlId=oac(cf))], behaviour("s3"))
    assert get(sandbox, other, "/index.html").status_code == 403


def test_origin_access_identity(sandbox, cf, s3):
    bucket = bucket_with(s3, {"x": "legacy"})
    identity = cf.create_cloud_front_origin_access_identity(CloudFrontOriginAccessIdentityConfig={
        "CallerReference": uuid.uuid4().hex, "Comment": ""})["CloudFrontOriginAccessIdentity"]["Id"]
    origin = s3_origin(bucket)
    origin["S3OriginConfig"]["OriginAccessIdentity"] = f"origin-access-identity/cloudfront/{identity}"
    dist = distribution(cf, [origin], behaviour("s3"))
    assert get(sandbox, dist, "/x").status_code == 403
    allow(s3, bucket, {"AWS": f"arn:aws:iam::cloudfront:user/CloudFront Origin Access Identity {identity}"})
    cf.create_invalidation(DistributionId=dist["Id"], InvalidationBatch={
        "CallerReference": "1", "Paths": items(["/*"])})
    assert get(sandbox, dist, "/x").text == "legacy"


def test_cache_invalidation_and_custom_errors(sandbox, cf, s3):
    bucket = bucket_with(s3, {"page.html": "one", "errors/404.html": "gone"})
    dist = distribution(
        cf, [s3_origin(bucket, OriginAccessControlId=oac(cf))], behaviour("s3"),
        CustomErrorResponses=items([{"ErrorCode": 403, "ResponsePagePath": "/errors/404.html",
                                     "ResponseCode": "404", "ErrorCachingMinTTL": 0}]),
        Aliases=items([f"{bucket}.example.test"]),
        ViewerCertificate={"ACMCertificateArn": "arn:aws:acm:us-east-1:000000000000:certificate/x",
                           "SSLSupportMethod": "sni-only"})
    allow(s3, bucket, SERVICE)
    assert get(sandbox, dist, "/page.html").text == "one"
    s3.put_object(Bucket=bucket, Key="page.html", Body="two")
    assert get(sandbox, f"{bucket}.example.test", "/page.html").text == "one"
    cf.create_invalidation(DistributionId=dist["Id"], InvalidationBatch={
        "CallerReference": "1", "Paths": items(["/page*"])})
    assert get(sandbox, dist, "/page.html").text == "two"
    missing = get(sandbox, dist, "/missing")
    assert missing.status_code == 404 and missing.text == "gone"
    with pytest.raises(ClientError) as e:
        distribution(cf, [s3_origin(bucket)], behaviour("s3"), Aliases=items([f"{bucket}.example.test"]))
    assert e.value.response["Error"]["Code"] == "CNAMEAlreadyExists"


def test_behaviours_forwarding_and_methods(sandbox, cf, origins):
    dist = distribution(
        cf, [custom("app", origins["ok"], OriginPath="/base",
                    CustomHeaders=items([{"HeaderName": "x-secret", "HeaderValue": "s"}]))],
        behaviour("app"),
        [behaviour("app", PathPattern="/api/*", CachePolicyId=CACHING_DISABLED,
                   OriginRequestPolicyId=ALL_VIEWER_EXCEPT_HOST,
                   methods=["GET", "HEAD", "OPTIONS", "PUT", "PATCH", "POST", "DELETE"]),
         behaviour("app", PathPattern="*.secure", ViewerProtocolPolicy="redirect-to-https")])
    seen = get(sandbox, dist, "/x%20y?a=1", headers={"x-extra": "no", "cookie": "c=1"}).json()
    assert seen["path"] == "/base/x%20y" and seen["headers"]["x-secret"] == "s"
    assert "x-extra" not in seen["headers"] and "cookie" not in seen["headers"]
    assert seen["headers"]["user-agent"] == "Amazon CloudFront" and seen["headers"]["host"].startswith("localhost")

    for method in ["GET", "POST", "PUT", "PATCH", "DELETE", "OPTIONS"]:
        r = get(sandbox, dist, "/api/items?q=%2F&b", method=method, headers={"x-extra": "yes", "cookie": "c=1"},
                data="hello" if method in ("POST", "PUT", "PATCH") else None)
        assert r.status_code == 200, (method, r.text)
        seen = r.json()
        assert seen["method"] == method and seen["path"] == "/base/api/items?q=%2F&b"
        assert seen["headers"]["x-extra"] == "yes" and seen["headers"]["cookie"] == "c=1"
        if method in ("POST", "PUT", "PATCH"):
            assert seen["body"] == "hello"
    assert get(sandbox, dist, "/api/items", method="HEAD").status_code == 200
    assert get(sandbox, dist, "/other", method="POST").status_code == 403
    r = get(sandbox, dist, "/a.secure?z=1")
    assert r.status_code == 301 and r.headers["location"] == f"https://{dist['DomainName']}/a.secure?z=1"

    count = len(Origin.hits)
    for _ in range(3):
        assert get(sandbox, dist, "/cached").status_code == 200
    assert len(Origin.hits) == count + 1


def test_origin_group_failover(sandbox, cf, origins):
    group = {"Id": "group", "FailoverCriteria": {"StatusCodes": items([503])},
             "Members": items([{"OriginId": "first"}, {"OriginId": "second"}])}
    dist = distribution(cf, [custom("first", origins["down"]), custom("second", origins["ok"])],
                        behaviour("group", CachePolicyId=CACHING_DISABLED, methods=["GET", "HEAD", "OPTIONS"]),
                        OriginGroups=items([group]))
    r = get(sandbox, dist, "/f")
    assert r.status_code == 200 and r.json()["origin"] == "ok"
    # A status outside the criteria stays with the first origin's answer.
    other = get(sandbox, dist, "/status/500")
    assert other.status_code == 500 and other.json()["origin"] == "down"

    dead = distribution(cf, [custom("first", 1), custom("second", origins["ok"])], behaviour("group"),
                        OriginGroups=items([group]))
    assert get(sandbox, dead, "/f").json()["origin"] == "ok"
    alone = distribution(cf, [custom("first", 1)], behaviour("first"))
    r = get(sandbox, alone, "/")
    assert r.status_code == 502 and "could not connect" in r.text


def test_response_headers_policy_geo_and_disabled(sandbox, cf, origins):
    policy = cf.create_response_headers_policy(ResponseHeadersPolicyConfig={
        "Name": "p-" + uuid.uuid4().hex[:8],
        "CorsConfig": {"AccessControlAllowOrigins": items(["https://app.example.test"]),
                       "AccessControlAllowHeaders": items(["*"]), "AccessControlAllowMethods": items(["GET"]),
                       "AccessControlAllowCredentials": False, "OriginOverride": True},
        "SecurityHeadersConfig": {"FrameOptions": {"Override": True, "FrameOption": "DENY"},
                                  "ContentTypeOptions": {"Override": True}},
        "CustomHeadersConfig": items([{"Header": "x-env", "Value": "test", "Override": True}]),
        "RemoveHeadersConfig": items([{"Header": "server"}])})["ResponseHeadersPolicy"]["Id"]
    dist = distribution(
        cf, [custom("app", origins["ok"])], behaviour("app", ResponseHeadersPolicyId=policy),
        Restrictions={"GeoRestriction": {"RestrictionType": "blacklist", **items(["KP"])}})
    r = get(sandbox, dist, "/h", headers={"origin": "https://app.example.test"})
    assert r.headers["x-frame-options"] == "DENY" and r.headers["x-content-type-options"] == "nosniff"
    assert r.headers["x-env"] == "test" and "server" not in r.headers
    assert r.headers["access-control-allow-origin"] == "https://app.example.test"
    assert get(sandbox, dist, "/h", headers={"cloudfront-viewer-country": "KP"}).status_code == 403
    assert get(sandbox, dist, "/h", headers={"cloudfront-viewer-country": "DE"}).status_code == 200
    assert get(sandbox, "nobody.cloudfront.net").status_code == 403
    off = distribution(cf, [custom("app", origins["ok"])], behaviour("app"))
    config = cf.get_distribution_config(Id=off["Id"])
    config["DistributionConfig"]["Enabled"] = False
    cf.update_distribution(Id=off["Id"], IfMatch=config["ETag"], DistributionConfig=config["DistributionConfig"])
    assert get(sandbox, off).status_code == 403


@pytest.fixture(scope="module")
def enforcing():
    yield from start({"MCLE_IAM": "enforce"})


def test_viewers_need_no_credentials_under_iam_enforce(enforcing):
    body = requests.post(f"{enforcing}/_mcle/sandboxes", json={"id": "cf-iam-admin"}).json()
    sandbox = (enforcing, body)
    cf, s3 = client(sandbox, "cloudfront"), client(sandbox, "s3")
    bucket = bucket_with(s3, {"x": "private"})
    dist = distribution(cf, [s3_origin(bucket, OriginAccessControlId=oac(cf))], behaviour("s3"))
    assert get(sandbox, dist, "/x").status_code == 403
    allow(s3, bucket, SERVICE, {"StringEquals": {"AWS:SourceArn": dist["ARN"]}})
    cf.create_invalidation(DistributionId=dist["Id"], InvalidationBatch={
        "CallerReference": "1", "Paths": items(["/*"])})
    r = get(sandbox, dist, "/x")
    assert r.status_code == 200 and r.text == "private", r.text


def make_function(cf, code, stores=(), publish=True):
    name = "fn-" + uuid.uuid4().hex[:8]
    config = {"Comment": "t", "Runtime": "cloudfront-js-2.0"}
    if stores:
        config["KeyValueStoreAssociations"] = items([{"KeyValueStoreARN": a} for a in stores])
    r = cf.create_function(Name=name, FunctionConfig=config, FunctionCode=code.encode())
    if publish:
        cf.publish_function(Name=name, IfMatch=r["ETag"])
    return r["FunctionSummary"]["FunctionMetadata"]["FunctionARN"]


def test_functions_route_rewrite_and_answer(sandbox, cf, origins):
    request = make_function(cf, """
import cf from 'cloudfront';
function handler(event) {
    const request = event.request;
    const country = request.headers['cloudfront-viewer-country'];
    if (request.uri === '/hello') {
        return { statusCode: 200, statusDescription: 'OK', body: 'made at the edge',
                 headers: { 'content-type': { value: 'text/plain' } }, cookies: { seen: { value: '1' } } };
    }
    if (request.uri === '/boom') { throw new Error('boom'); }
    if (country && country.value === 'DE') { cf.selectRequestOriginById('eu'); }
    if (country && country.value === 'FR') {
        cf.createRequestOriginGroup({ originIds: [{ originId: 'broken' }, { originId: 'eu' }],
                                      failoverCriteria: { statusCodes: [503] } });
    }
    if (request.uri === '/moved') { cf.updateRequestOrigin({ originPath: '/v2' }); }
    request.headers['x-rewritten'] = { value: request.querystring.a ? request.querystring.a.value : 'no' };
    request.uri = '/r' + request.uri;
    return request;
}
""")
    response = make_function(cf, """
function handler(event) {
    event.response.headers['x-after'] = { value: String(event.response.statusCode) };
    return event.response;
}
""")
    geo = cf.create_cache_policy(CachePolicyConfig={
        "Name": "geo-" + uuid.uuid4().hex[:8], "MinTTL": 0, "DefaultTTL": 0, "MaxTTL": 0,
        "ParametersInCacheKeyAndForwardedToOrigin": {
            "EnableAcceptEncodingGzip": False,
            "HeadersConfig": {"HeaderBehavior": "whitelist",
                              "Headers": items(["CloudFront-Viewer-Country", "x-rewritten"])},
            "CookiesConfig": {"CookieBehavior": "none"},
            "QueryStringsConfig": {"QueryStringBehavior": "all"}}})["CachePolicy"]["Id"]
    associations = items([{"FunctionARN": request, "EventType": "viewer-request"},
                          {"FunctionARN": response, "EventType": "viewer-response"}])
    dist = distribution(cf, [custom("us", origins["ok"]), custom("eu", origins["ok"], OriginPath="/eu"),
                             custom("broken", origins["down"])],
                        behaviour("us", CachePolicyId=geo, FunctionAssociations=associations))
    seen = get(sandbox, dist, "/p?a=b").json()
    assert seen["path"] == "/r/p?a=b" and seen["headers"]["x-rewritten"] == "b"
    assert get(sandbox, dist, "/p").headers["x-after"] == "200"
    assert get(sandbox, dist, "/p", headers={"cloudfront-viewer-country": "DE"}).json()["path"] == "/eu/r/p"
    failed_over = get(sandbox, dist, "/p", headers={"cloudfront-viewer-country": "FR"}).json()
    assert failed_over["origin"] == "ok" and failed_over["path"] == "/eu/r/p"
    assert get(sandbox, dist, "/moved").json()["path"] == "/v2/r/moved"

    made = get(sandbox, dist, "/hello")
    assert made.text == "made at the edge" and made.cookies["seen"] == "1" and "x-after" not in made.headers
    assert made.headers["x-cache"] == "FunctionGeneratedResponse from cloudfront"
    boom = get(sandbox, dist, "/boom")
    assert boom.status_code == 503 and "boom" in boom.text
    # Not for errors of the origin.
    assert "x-after" not in get(sandbox, dist, "/status/404").headers


def test_function_associations_are_checked(cf, origins):
    unpublished = make_function(cf, "function handler(event) { return event.request; }", publish=False)
    published = make_function(cf, "function handler(event) { return event.request; }")
    for association in [
        {"FunctionARN": unpublished, "EventType": "viewer-request"},
        {"FunctionARN": published, "EventType": "origin-request"},
        {"FunctionARN": published + "x", "EventType": "viewer-request"},
    ]:
        with pytest.raises(ClientError) as e:
            distribution(cf, [custom("app", origins["ok"])],
                         behaviour("app", FunctionAssociations=items([association])))
        assert e.value.response["Error"]["Code"] in ("InvalidFunctionAssociation", "NoSuchFunctionExists")
    with pytest.raises(ClientError) as e:
        distribution(cf, [custom("app", origins["ok"])], behaviour("nowhere"))
    assert e.value.response["Error"]["Code"] == "NoSuchOrigin"
    dist = distribution(cf, [custom("app", origins["ok"])], behaviour(
        "app", FunctionAssociations=items([{"FunctionARN": published, "EventType": "viewer-request"}])))
    name = published.rsplit("/", 1)[1]
    with pytest.raises(ClientError) as e:
        cf.delete_function(Name=name, IfMatch=cf.describe_function(Name=name)["ETag"])
    assert e.value.response["Error"]["Code"] == "FunctionInUse", dist


# verifies(L2): aws/cloudfront: CreateDistribution, ListCachePolicies, ListOriginRequestPolicies, ListResponseHeadersPolicies
def test_managed_policies(cf, sandbox, origins):
    forward = {
        "33f36d7e-f396-46d9-90e0-52428a34d9dc": {"cloudfront-viewer-country", "x-custom", "user-agent", "host"},
        "59781a5b-3903-41f3-afcb-af62929ccde1": {"origin"},
        "acba4595-bd28-49b8-b9fe-13317c0390fa": {"user-agent", "referer"},
        "bf0718e1-ba1e-49d1-88b1-f726733018ae": {"host"},
    }
    sent = {"CloudFront-Viewer-Country": "DE", "X-Custom": "1", "User-Agent": "ua", "Referer": "http://r",
            "Origin": "http://o"}
    for policy, expected in forward.items():
        d = distribution(cf, [custom("o", origins["ok"])], behaviour(
            "o", CachePolicyId=CACHING_DISABLED, OriginRequestPolicyId=policy,
            ResponseHeadersPolicyId="eaab4381-ed33-4a86-88ca-d9558dc6cd63"))
        r = get(sandbox, d, "/a", headers=sent)
        seen = r.json()["headers"]
        kept = {k.lower() for k, v in sent.items() if seen.get(k.lower()) == v}
        if seen["host"] == d["DomainName"]:
            kept.add("host")
        assert kept & expected == expected, policy
        if len(expected) < 3:
            assert kept == expected, policy
        assert r.headers["x-content-type-options"] == "nosniff" and r.headers["access-control-allow-origin"] == "*"

    listed = cf.get_origin_request_policy(Id="88a5eaf4-2fd4-4709-b370-b4c650ea3fcf")["OriginRequestPolicy"]
    assert "origin" in listed["OriginRequestPolicyConfig"]["HeadersConfig"]["Headers"]["Items"]

    for policy, key_has_query in [("83da9c7e-98b4-4e11-a168-04f0df8e2c65", False),
                                  ("4cc15a8a-d715-48a4-82b8-cc0b614638fe", True)]:
        d = distribution(cf, [custom("o", origins["ok"])], behaviour("o", CachePolicyId=policy))
        get(sandbox, d, "/cached?a=1")
        assert get(sandbox, d, "/cached?a=1").headers["x-cache"] == "Hit from cloudfront"
        other = get(sandbox, d, "/cached?a=2").headers["x-cache"]
        assert other == ("Miss" if key_has_query else "Hit") + " from cloudfront"
        get(sandbox, d, "/plain")
        assert get(sandbox, d, "/plain").headers["x-cache"] == "Miss from cloudfront"
