# verifies(L2): aws/cloudfront: TestFunction
# verifies(L2): aws/cloudfrontkeyvaluestore: DescribeKeyValueStore, ListKeys, GetKey, PutKey, DeleteKey, UpdateKeys
import json
import uuid

import boto3
import pytest
from botocore import UNSIGNED
from botocore.config import Config
from botocore.exceptions import ClientError


def client(sandbox, name, **kw):
    url, sb = sandbox
    return boto3.client(name, endpoint_url=url, region_name="us-east-1",
                        aws_access_key_id=sb["access_key"], aws_secret_access_key="x", **kw)


@pytest.fixture
def cf(sandbox):
    return client(sandbox, "cloudfront")


@pytest.fixture
def kv(sandbox):
    """The key value data client. It would put the account id before the host, which nothing
    resolves here, and signs with SigV4A, which needs awscrt; both are switched off."""
    url, sb = sandbox
    c = boto3.client("cloudfront-keyvaluestore", endpoint_url=url, region_name="us-east-1",
                     config=Config(signature_version=UNSIGNED))

    def fix(request, **_):
        request.url = request.url.replace("//000000000000.", "//", 1)
        request.headers["x-mcle-sandbox"] = sb["id"]

    c.meta.events.register("before-send", fix)
    return c


def err(call, **kw):
    with pytest.raises(ClientError) as e:
        call(**kw)
    return e.value.response["Error"]["Code"]


def make(cf, code, runtime="cloudfront-js-2.0", stores=()):
    name = "fn-" + uuid.uuid4().hex[:8]
    config = {"Comment": "t", "Runtime": runtime}
    if stores:
        config["KeyValueStoreAssociations"] = {
            "Quantity": len(stores), "Items": [{"KeyValueStoreARN": a} for a in stores]}
    r = cf.create_function(Name=name, FunctionConfig=config, FunctionCode=code.encode())
    return name, r["ETag"]


def viewer_request(uri="/index.html", headers=None, **extra):
    return {"version": "1.0", "context": {"eventType": "viewer-request"},
            "viewer": {"ip": "198.51.100.1"},
            "request": {"method": "GET", "uri": uri, "querystring": {}, "cookies": {},
                        "headers": headers or {"host": {"value": "d1.cloudfront.net"}}, **extra}}


def run(cf, fn, event, **kw):
    name, etag = fn
    r = cf.test_function(Name=name, IfMatch=etag, EventObject=json.dumps(event).encode(), **kw)["TestResult"]
    out = json.loads(r["FunctionOutput"]) if r.get("FunctionOutput") else None
    return r, out, r.get("FunctionErrorMessage", "")


@pytest.mark.parametrize("runtime", ["cloudfront-js-1.0", "cloudfront-js-2.0"])
def test_rewrite_redirect_and_logs(cf, runtime):
    fn = make(cf, """
var crypto = require('crypto');
function handler(event) {
    var request = event.request;
    if (request.uri === '/old') {
        return { statusCode: 301, statusDescription: 'Moved',
                 headers: { location: { value: '/new' } } };
    }
    console.log('uri', request.uri);
    request.headers['x-digest'] = { value: crypto.createHash('sha256').update(request.uri).digest('hex') };
    request.uri = request.uri + 'index.html';
    return request;
}
""", runtime)
    r, out, error = run(cf, fn, viewer_request("/docs/"))
    assert not error
    assert out["request"]["uri"] == "/docs/index.html" and len(out["request"]["headers"]["x-digest"]["value"]) == 64
    assert r["FunctionExecutionLogs"] == ["uri /docs/"]
    assert 1 <= int(r["ComputeUtilization"]) <= 100
    assert r["FunctionSummary"]["FunctionConfig"]["Runtime"] == runtime
    _, out, _ = run(cf, fn, viewer_request("/old"))
    assert out["response"]["statusCode"] == 301 and out["response"]["headers"]["location"]["value"] == "/new"


def test_runtimes_differ(cf):
    old = make(cf, "function handler(event) { const x = 1; return event.request; }", "cloudfront-js-1.0")
    assert '"const" statement is not supported' in run(cf, old, viewer_request())[2]
    imports = "import cf from 'cloudfront'; function handler(event) { return event.request; }"
    assert '"import" statement' in run(cf, make(cf, imports, "cloudfront-js-1.0"), viewer_request())[2]
    assert not run(cf, make(cf, imports), viewer_request())[2]
    modern = make(cf, "async function handler(event) { const x = await 'y'; event.request.uri = '/' + x; return event.request; }")
    assert run(cf, modern, viewer_request())[1]["request"]["uri"] == "/y"
    no_buffer = make(cf, "function handler(event) { require('buffer'); return event.request; }", "cloudfront-js-1.0")
    assert "Cannot find module" in run(cf, no_buffer, viewer_request())[2]


@pytest.mark.parametrize("code, message", [
    ("require('fs');", "Cannot find module"),
    ("process.exit(1);", "process is not defined"),
    ("setTimeout(function () {}, 1);", "setTimeout is not defined"),
    ("eval('1');", "Code generation from strings disallowed"),
    ("while (true) {}", "compute limit"),
    ("event.request.headers.host = {value: 'other'};", "read-only header host"),
    ("event.request.headers['x-edge-location'] = {value: 'a'};", "disallowed header x-edge-location"),
    ("event.request.method = 'PUT';", "cannot change the request method"),
    ("return {statusCode: 'ok'};", "statusCode must be an integer"),
    ("return {statusCode: 200, body: 'x'.repeat(50000)};", "larger than 40 KB"),
    ("return 1;", "must return a request or a response"),
], ids=["fs", "process", "timer", "eval", "loop", "host", "edge-header", "method", "status", "body", "number"])
def test_refused(cf, code, message):
    fn = make(cf, "function handler(event) { %s return event.request; }" % code)
    r, out, error = run(cf, fn, viewer_request())
    assert message in error and out is None, error


def test_stages_etags_and_limits(cf):
    name, etag = make(cf, "function handler(event) { event.request.uri = '/one'; return event.request; }")
    event = json.dumps(viewer_request()).encode()
    assert err(cf.test_function, Name=name, IfMatch="stale", EventObject=event) == "InvalidIfMatchVersion"
    assert err(cf.test_function, Name=name, IfMatch=etag, Stage="LIVE", EventObject=event) == "NoSuchFunctionExists"
    assert err(cf.test_function, Name=name, IfMatch=etag, EventObject=b"{}") == "InvalidArgument"
    cf.publish_function(Name=name, IfMatch=etag)
    new = cf.update_function(Name=name, IfMatch=etag, FunctionConfig={"Comment": "t", "Runtime": "cloudfront-js-2.0"},
                             FunctionCode=b"function handler(event) { event.request.uri = '/two'; return event.request; }")
    assert run(cf, (name, new["ETag"]), viewer_request())[1]["request"]["uri"] == "/two"
    live = cf.describe_function(Name=name, Stage="LIVE")["ETag"]
    assert run(cf, (name, live), viewer_request(), Stage="LIVE")[1]["request"]["uri"] == "/one"
    big = b"function handler(e) { return e.request; } //" + b"x" * 10240
    assert err(cf.create_function, Name="big", FunctionCode=big,
               FunctionConfig={"Comment": "t", "Runtime": "cloudfront-js-2.0"}) == "FunctionSizeLimitExceeded"


def test_viewer_response(cf):
    fn = make(cf, """
function handler(event) {
    var response = event.response;
    response.headers['strict-transport-security'] = { value: 'max-age=1' };
    return response;
}
""")
    event = viewer_request()
    event["context"]["eventType"] = "viewer-response"
    event["response"] = {"statusCode": 200, "statusDescription": "OK", "headers": {}, "cookies": {}}
    _, out, error = run(cf, fn, event)
    assert not error and out["response"]["headers"]["strict-transport-security"]["value"] == "max-age=1"


def test_key_value_data(cf, kv):
    store = cf.create_key_value_store(Name="k-" + uuid.uuid4().hex[:8])["KeyValueStore"]
    arn = store["ARN"]
    d = kv.describe_key_value_store(KvsARN=arn)
    assert d["ItemCount"] == 0 and d["Status"] == "READY"
    assert err(kv.put_key, KvsARN=arn, Key="a", Value="1", IfMatch="stale") == "ConflictException"
    p = kv.put_key(KvsARN=arn, Key="a", Value="1", IfMatch=d["ETag"])
    assert p["ItemCount"] == 1 and p["ETag"] != d["ETag"]
    u = kv.update_keys(KvsARN=arn, IfMatch=p["ETag"], Puts=[{"Key": "b", "Value": "22"}, {"Key": "c", "Value": "3"}],
                       Deletes=[{"Key": "a"}])
    assert u["ItemCount"] == 2 and u["TotalSizeInBytes"] == 5
    first = kv.list_keys(KvsARN=arn, MaxResults=1)
    assert first["Items"] == [{"Key": "b", "Value": "22"}]
    assert kv.list_keys(KvsARN=arn, NextToken=first["NextToken"])["Items"] == [{"Key": "c", "Value": "3"}]
    assert kv.get_key(KvsARN=arn, Key="c")["Value"] == "3"
    gone = kv.delete_key(KvsARN=arn, Key="c", IfMatch=u["ETag"])
    assert gone["ItemCount"] == 1
    assert err(kv.get_key, KvsARN=arn, Key="c") == "ResourceNotFoundException"
    assert err(kv.describe_key_value_store, KvsARN=arn + "x") == "ResourceNotFoundException"


def test_import_and_geo_routing(cf, kv, sandbox):
    s3 = client(sandbox, "s3")
    bucket = "import-" + uuid.uuid4().hex[:8]
    s3.create_bucket(Bucket=bucket)
    s3.put_object(Bucket=bucket, Key="data.json",
                  Body=json.dumps({"data": [{"key": "DE", "value": "eu,us"}, {"key": "default", "value": "us,eu"}]}))
    store = cf.create_key_value_store(
        Name="geo-" + uuid.uuid4().hex[:8],
        ImportSource={"SourceType": "S3", "SourceARN": f"arn:aws:s3:::{bucket}/data.json"})["KeyValueStore"]
    assert kv.get_key(KvsARN=store["ARN"], Key="DE")["Value"] == "eu,us"

    fn = make(cf, """
import cf from 'cloudfront';

const kvs = cf.kvs();

async function handler(event) {
    const request = event.request;
    const header = request.headers['cloudfront-viewer-country'];
    const country = header && (await kvs.exists(header.value)) ? header.value : 'default';
    const [first, second] = (await kvs.get(country)).split(',');
    console.log(country, await kvs.count(), (await kvs.meta()).keyCount);
    cf.createRequestOriginGroup({
        originIds: [{ originId: first }, { originId: second }],
        failoverCriteria: { statusCodes: [500, 503] },
    });
    return request;
}
""", stores=[store["ARN"]])
    r, out, error = run(cf, fn, viewer_request(headers={"cloudfront-viewer-country": {"value": "DE"}}))
    assert not error, error
    group = out["origin"]["createRequestOriginGroup"]
    assert [o["originId"] for o in group["originIds"]] == ["eu", "us"]
    assert r["FunctionExecutionLogs"] == ["DE 2 2"]
    assert run(cf, fn, viewer_request())[1]["origin"]["createRequestOriginGroup"]["originIds"][0]["originId"] == "us"

    d = cf.describe_key_value_store(Name=store["Name"])
    assert err(cf.delete_key_value_store, Name=store["Name"], IfMatch=d["ETag"]) == "CannotDeleteEntityWhileInUse"


@pytest.mark.parametrize("helper, message", [
    ("cf.updateRequestOrigin({domain: 'a'})", 'unknown property "domain"'),
    ("cf.updateRequestOrigin({connectionAttempts: 9})", "connectionAttempts must be an integer from 1 to 3"),
    ("cf.selectRequestOriginById('')", "originId must be a non-empty string"),
    ("cf.createRequestOriginGroup({originIds: [{originId: 'a'}]})", "exactly two origins"),
    ("cf.createRequestOriginGroup({originIds: [{originId: 'a'}, {originId: 'b'}], "
     "failoverCriteria: {statusCodes: [200]}})", "statusCodes must be one of"),
    ("cf.kvs()", "no key value store is associated"),
], ids=["unknown", "attempts", "select", "one-origin", "codes", "no-store"])
def test_helper_arguments(cf, helper, message):
    fn = make(cf, "import cf from 'cloudfront'; function handler(event) { %s; return event.request; }" % helper)
    error = run(cf, fn, viewer_request())[2]
    assert message in error, error
