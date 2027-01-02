# CloudFront and edge code

Use MCLE to test CloudFront Functions and Lambda@Edge without a shared AWS account:
`TestFunction` runs the function, and a distribution answers requests.

!!! warning
    The JavaScript engine is Node.js, not CloudFront's. A test that passes here is not proof
    that the code is accepted or behaves the same on AWS. Keep one deploy-time test on AWS.

## What a test here proves

| Checked here | Still needs AWS |
|---|---|
| The function's logic for the events you give it, and the shape of what it returns | That the CloudFront engine accepts the syntax and built-ins you use |
| Read-only and disallowed headers, status codes, the 10 KB code and 40 KB result limits | Compute utilization, memory limits and throttling |
| Key value store lookups and the origin helpers' arguments | Propagation to edge locations, and how long it takes |
| Which behaviour, origin and function a request reaches; failover; TTLs and invalidation | Caching across edge locations, compression, HTTP/2 and HTTP/3, TLS and certificates |
| That a private bucket is readable only through its origin access control or identity | IAM for the deploying identity, WAF, signed URLs and cookies, field-level encryption |

## CloudFront Functions

Both runtimes are offered. `cloudfront-js-1.0` refuses `const`, `let`, `async`, `await` and
`import`; `cloudfront-js-2.0` adds `import cf from 'cloudfront'`, `async`/`await`, `Buffer`,
`atob` and `btoa`. `crypto` and `querystring` are in both. There is no network, file system,
timer, `process` or other module. Node.js must be installed (or named in `MCLE_NODE`).

The code runs in a separate process, as Lambda functions do. The `vm` context inside it keeps
Node's globals out of the function; it is not a security boundary, so run only code you trust.

The `cloudfront` module has `cf.kvs()` (`get`, `exists`, `meta`, `count`) over the
[KeyValueStore](#key-value-stores) associated with the function, and `updateRequestOrigin`,
`selectRequestOriginById` and `createRequestOriginGroup`. `TestFunction` reports an origin
change as `origin` in `FunctionOutput`.

## Requesting a distribution

Send the distribution's domain name, or one of its aliases, in `Host`. Curl and browsers also
resolve `<id>.cloudfront.localhost` to your machine.

```sh
curl -H "Host: d111abc.cloudfront.net" http://127.0.0.1:4700/index.html
curl http://d111abc.cloudfront.localhost:4700/index.html
```

- A distribution outside the default sandbox is found by alias when the request carries
  `x-mcle-sandbox`, and so is its domain name.
- Origins are S3 buckets of MCLE (`<bucket>.s3.<region>.amazonaws.com`) or custom origins on
  this machine: `localhost`, a loopback address or an MCLE endpoint. Other addresses answer 502.
- A bucket is read only if its policy allows it: `cloudfront.amazonaws.com` (with
  `AWS:SourceArn`) for origin access control, the identity for origin access identity, or
  `"*"`. This is checked even when `--iam` is off. Viewers need no credentials.
- Behaviour path patterns, allowed methods, viewer protocol policy, cache and origin request
  policies (or `ForwardedValues`), origin groups, custom error responses, response headers
  policies, geo restrictions, the default root object and invalidations are applied.
- Responses are kept in memory for their TTL, and carry `X-Cache`, `Via` and `Age`.
- There is no geography. Send `CloudFront-Viewer-Country` (and `CloudFront-Viewer-Address`) to
  say where the viewer is. As on AWS, a function or origin sees them only if a cache policy
  or origin request policy names them.
- A function's `console.log` lines go to the server's standard error.

## Lambda@Edge

Publish a version of the function in `us-east-1` and name its ARN in
`LambdaFunctionAssociations`. The four events run with the edge event and response shapes,
including `IncludeBody` and changes to the origin. The association is refused for the same
reasons AWS gives: no numbered version, environment variables, layers, arm64, or a size,
memory or timeout over the limit for the event. A failing function answers 503 and an
invalid result 502. Logs are the function's own; they are not written to a region of the edge
location.

## Key value stores

`CreateKeyValueStore` (with an optional S3 import) and the data plane (`DescribeKeyValueStore`,
`GetKey`, `ListKeys`, `PutKey`, `DeleteKey`, `UpdateKeys`) are served. Changes are visible at
once. SigV4A signatures are accepted without being verified. boto3 needs two settings
here: it signs with SigV4A only when `botocore[crt]` is installed, and it puts the account ID in front
of the endpoint's host.

```python
from botocore import UNSIGNED
from botocore.config import Config

kv = boto3.client("cloudfront-keyvaluestore", endpoint_url="http://127.0.0.1:4700",
                  region_name="us-east-1", config=Config(signature_version=UNSIGNED))

def drop_account(request, **_):
    request.url = request.url.replace("//000000000000.", "//", 1)

kv.meta.events.register("before-send", drop_account)
```

## Example

A function that sends German viewers to `/de`, tested on its own and through a distribution:

```python
import boto3, requests

url = "http://127.0.0.1:4700"
session = dict(endpoint_url=url, region_name="us-east-1",
               aws_access_key_id="test", aws_secret_access_key="test")
cf = boto3.client("cloudfront", **session)

code = b"""
function handler(event) {
    var request = event.request;
    var country = request.headers['cloudfront-viewer-country'];
    if (country && country.value === 'DE') { request.uri = '/de' + request.uri; }
    return request;
}
"""
created = cf.create_function(Name="geo", FunctionCode=code,
                             FunctionConfig={"Comment": "", "Runtime": "cloudfront-js-2.0"})
event = b'''{"version": "1.0", "context": {"eventType": "viewer-request"}, "viewer": {"ip": "1.2.3.4"},
  "request": {"method": "GET", "uri": "/a", "querystring": {}, "cookies": {},
              "headers": {"cloudfront-viewer-country": {"value": "DE"}}}}'''
result = cf.test_function(Name="geo", IfMatch=created["ETag"], EventObject=event)["TestResult"]
assert '"uri":"/de/a"' in result["FunctionOutput"]

published = cf.publish_function(Name="geo", IfMatch=created["ETag"])
# ... create a distribution that associates published["FunctionSummary"] with viewer-request,
# with a cache policy that names CloudFront-Viewer-Country, in front of your bucket, then:
# requests.get(url + "/a", headers={"Host": domain, "CloudFront-Viewer-Country": "DE"})
```
