import io
import json
import uuid
import zipfile

import pytest
from botocore.exceptions import ClientError

from test_aws_cloudfront_serving import (ALL_VIEWER_EXCEPT_HOST, CACHING_DISABLED, behaviour, cf, client, custom,
                                         distribution, get, items, make_function, origins)  # noqa: F401

TRUST = json.dumps({"Version": "2012-10-17", "Statement": [{
    "Effect": "Allow", "Action": "sts:AssumeRole",
    "Principal": {"Service": ["lambda.amazonaws.com", "edgelambda.amazonaws.com"]}}]})


@pytest.fixture
def deploy(sandbox):
    iam, functions = client(sandbox, "iam"), client(sandbox, "lambda")
    role = iam.create_role(RoleName="edge-" + uuid.uuid4().hex[:8], AssumeRolePolicyDocument=TRUST)["Role"]["Arn"]

    def run(code, **kw):
        package = io.BytesIO()
        with zipfile.ZipFile(package, "w") as z:
            z.writestr("index.js", code)
        name = "edge-" + uuid.uuid4().hex[:8]
        functions.create_function(FunctionName=name, Runtime="nodejs20.x", Handler="index.handler",
                                  Role=kw.pop("Role", role), Code={"ZipFile": package.getvalue()}, **kw)
        return functions.publish_version(FunctionName=name)["FunctionArn"]

    return run


def associate(*pairs, **kw):
    return items([{"EventType": event, "LambdaFunctionARN": arn, **kw} for event, arn in pairs])


VIEWER_REQUEST = """
exports.handler = async (event) => {
  const { config, request } = event.Records[0].cf;
  if (request.uri === '/old') {
    return { status: '302', statusDescription: 'Found',
             headers: { location: [{ key: 'Location', value: '/new' }] } };
  }
  if (request.uri === '/crash') throw new Error('crashed');
  if (request.uri === '/bad') return { status: 302 };
  if (request.uri === '/host') request.headers.host = [{ key: 'Host', value: 'elsewhere' }];
  request.headers['x-event'] = [{ key: 'X-Event', value: config.eventType + ' ' + request.clientIp }];
  return request;
};
"""

ORIGIN_REQUEST = """
exports.handler = async (event) => {
  const { request } = event.Records[0].cf;
  const country = request.headers['cloudfront-viewer-country'];
  if (country && country[0].value === 'DE') {
    request.origin.custom.path = '/de';
  }
  if (request.uri === '/made') return { status: '200', body: 'from origin-request' };
  if (request.body) {
    const sent = Buffer.from(request.body.data, 'base64').toString();
    request.body.action = 'replace';
    request.body.encoding = 'text';
    request.body.data = sent.toUpperCase();
  }
  request.headers['x-origin-path'] = [{ value: request.origin.custom.path || '-' }];
  return request;
};
"""

ORIGIN_RESPONSE = """
exports.handler = (event, context, callback) => {
  const { request, response } = event.Records[0].cf;
  response.headers['x-origin-response'] = [{ value: response.status + ' ' + request.method }];
  callback(null, response);
};
"""

VIEWER_RESPONSE = """
exports.handler = async (event) => {
  const { response } = event.Records[0].cf;
  response.headers['strict-transport-security'] = [{ key: 'Strict-Transport-Security', value: 'max-age=1' }];
  return response;
};
"""


def test_four_triggers(sandbox, cf, origins, deploy):
    associations = items(
        associate(("viewer-request", deploy(VIEWER_REQUEST)), ("viewer-response", deploy(VIEWER_RESPONSE)))["Items"]
        + associate(("origin-request", deploy(ORIGIN_REQUEST)), ("origin-response", deploy(ORIGIN_RESPONSE)),)["Items"])
    for a in associations["Items"]:
        a["IncludeBody"] = a["EventType"] == "origin-request"
    geo = cf.create_origin_request_policy(OriginRequestPolicyConfig={
        "Name": "geo-" + uuid.uuid4().hex[:8],
        "HeadersConfig": {"HeaderBehavior": "whitelist",
                          "Headers": items(["CloudFront-Viewer-Country", "x-event"])},
        "CookiesConfig": {"CookieBehavior": "none"},
        "QueryStringsConfig": {"QueryStringBehavior": "all"}})["OriginRequestPolicy"]["Id"]
    dist = distribution(cf, [custom("app", origins["ok"])], behaviour(
        "app", CachePolicyId=CACHING_DISABLED, OriginRequestPolicyId=geo, LambdaFunctionAssociations=associations,
        methods=["GET", "HEAD", "OPTIONS", "PUT", "PATCH", "POST", "DELETE"]))

    r = get(sandbox, dist, "/page")
    assert r.status_code == 200, r.text
    seen = r.json()
    assert seen["headers"]["x-event"] == "viewer-request 127.0.0.1" and seen["headers"]["x-origin-path"] == "-"
    assert r.headers["x-origin-response"] == "200 GET" and r.headers["strict-transport-security"] == "max-age=1"

    assert get(sandbox, dist, "/page", headers={"cloudfront-viewer-country": "DE"}).json()["path"] == "/de/page"
    assert get(sandbox, dist, "/page", method="POST", data="shout").json()["body"] == "SHOUT"

    redirect = get(sandbox, dist, "/old")
    assert redirect.status_code == 302 and redirect.headers["location"] == "/new"
    assert redirect.headers["x-cache"] == "LambdaGeneratedResponse from cloudfront"
    assert get(sandbox, dist, "/made").text == "from origin-request"
    crash = get(sandbox, dist, "/crash")
    assert crash.status_code == 503 and "crashed" in crash.text
    assert get(sandbox, dist, "/bad").status_code == 502
    read_only = get(sandbox, dist, "/host")
    assert read_only.status_code == 502 and "read-only header host" in read_only.text
    # Errors of the origin reach origin-response and skip viewer-response.
    error = get(sandbox, dist, "/status/404")
    assert error.headers["x-origin-response"] == "404 GET" and "strict-transport-security" not in error.headers


def test_association_checks(cf, origins, deploy):
    code = "exports.handler = async (e) => e.Records[0].cf.request;"
    good = deploy(code)
    refused = [
        ("viewer-request", good.rsplit(":", 1)[0]),
        ("viewer-request", good.rsplit(":", 1)[0] + ":$LATEST"),
        ("viewer-request", good.rsplit(":", 1)[0] + ":99"),
        ("viewer-request", good.replace("us-east-1", "eu-west-1")),
        ("viewer-request", deploy(code, Environment={"Variables": {"A": "b"}})),
        ("viewer-request", deploy(code, Timeout=10)),
        ("viewer-request", deploy(code, MemorySize=256)),
    ]
    for event, arn in refused:
        with pytest.raises(ClientError) as e:
            distribution(cf, [custom("app", origins["ok"])],
                         behaviour("app", LambdaFunctionAssociations=associate((event, arn))))
        assert e.value.response["Error"]["Code"] == "InvalidLambdaFunctionAssociation", arn
    with pytest.raises(ClientError):
        distribution(cf, [custom("app", origins["ok"])], behaviour(
            "app", LambdaFunctionAssociations=associate(("origin-response", good), IncludeBody=True)))
    # The limits of origin events are wider.
    distribution(cf, [custom("app", origins["ok"])], behaviour(
        "app", LambdaFunctionAssociations=associate(("origin-request", deploy(code, Timeout=10, MemorySize=256)))))
    function = make_function(cf, "function handler(event) { return event.request; }")
    with pytest.raises(ClientError) as e:
        distribution(cf, [custom("app", origins["ok"])], behaviour(
            "app", LambdaFunctionAssociations=associate(("viewer-request", good)),
            FunctionAssociations=items([{"EventType": "viewer-response", "FunctionARN": function}])))
    assert e.value.response["Error"]["Code"] == "InvalidFunctionAssociation"
