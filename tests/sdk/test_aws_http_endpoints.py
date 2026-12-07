# verifies(L2): aws/httpendpoints: HttpGetRoot, HttpGetPath, HttpPostRoot, HttpPostPath, HttpPutRoot, HttpPutPath
# verifies(L2): aws/httpendpoints: HttpPatchRoot, HttpPatchPath, HttpDeleteRoot, HttpDeletePath, HttpHeadRoot, HttpHeadPath
# verifies(L2): aws/lambda: CreateFunctionUrlConfig, GetFunctionUrlConfig, UpdateFunctionUrlConfig, ListFunctionUrlConfigs, DeleteFunctionUrlConfig
# verifies(L1): aws/elbv2: CreateRule, DescribeRules, DeleteRule, RegisterTargets, DeregisterTargets, DescribeTargetHealth
import io
import json
import zipfile
from urllib.parse import urlparse

import boto3
import pytest
import requests

ROLE = "arn:aws:iam::000000000000:role/fn"

HANDLER = """
import base64, json

def handler(event, context):
    if event.get("version") == "2.0":
        if event["rawPath"] == "/plain":
            return {"plain": True, "q": event.get("queryStringParameters")}
        return {"statusCode": 201, "headers": {"x-fn": "url"}, "cookies": ["a=1"],
                "body": json.dumps({"path": event["rawPath"], "method": event["requestContext"]["http"]["method"],
                                    "body": event.get("body"), "b64": event["isBase64Encoded"]})}
    body = event["body"]
    if event["isBase64Encoded"]:
        body = base64.b64decode(body).hex()
    return {"statusCode": 200, "statusDescription": "200 OK", "isBase64Encoded": False,
            "headers": {"content-type": "application/json", "x-tg": event["requestContext"]["elb"]["targetGroupArn"]},
            "body": json.dumps({"path": event["path"], "method": event["httpMethod"],
                                "query": event["queryStringParameters"], "body": body,
                                "host": event["headers"]["host"]})}
"""


def zipped(files):
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w", zipfile.ZIP_DEFLATED) as z:
        for name, src in files.items():
            z.writestr(name, src)
    return buf.getvalue()


def clients(mcle, *names):
    return [boto3.client(n, endpoint_url=mcle, region_name="us-east-1",
                         aws_access_key_id="test", aws_secret_access_key="test") for n in names]


@pytest.fixture
def lam(mcle):
    """Lambda client that deletes the functions the test created in the shared default sandbox."""
    (c,) = clients(mcle, "lambda")
    before = {f["FunctionName"] for f in c.list_functions()["Functions"]}
    yield c
    for f in c.list_functions()["Functions"]:
        if f["FunctionName"] not in before:
            c.delete_function(FunctionName=f["FunctionName"])


def test_alb_routes_to_lambda(mcle, lam):
    (elb,) = clients(mcle, "elbv2")
    fn = lam.create_function(FunctionName="alb-target", Runtime="python3.12", Role=ROLE, Handler="app.handler",
                             Code={"ZipFile": zipped({"app.py": HANDLER})})["FunctionArn"]
    lb = elb.create_load_balancer(Name="web", Subnets=["subnet-1", "subnet-2"])["LoadBalancers"][0]
    tg = elb.create_target_group(Name="fn", TargetType="lambda")["TargetGroups"][0]["TargetGroupArn"]
    elb.register_targets(TargetGroupArn=tg, Targets=[{"Id": fn}])
    health = elb.describe_target_health(TargetGroupArn=tg)["TargetHealthDescriptions"]
    assert [(h["Target"]["Id"], h["TargetHealth"]["State"]) for h in health] == [(fn, "healthy")]

    listener = elb.create_listener(LoadBalancerArn=lb["LoadBalancerArn"], Protocol="HTTP", Port=80, DefaultActions=[
        {"Type": "fixed-response", "FixedResponseConfig": {"StatusCode": "404", "ContentType": "text/plain",
                                                           "MessageBody": "nothing here"}}])["Listeners"][0]
    larn = listener["ListenerArn"]
    rule = elb.create_rule(ListenerArn=larn, Priority=10, Conditions=[
        {"Field": "path-pattern", "PathPatternConfig": {"Values": ["/api/*"]}}],
        Actions=[{"Type": "forward", "TargetGroupArn": tg}])["Rules"][0]
    elb.create_rule(ListenerArn=larn, Priority=5, Conditions=[
        {"Field": "path-pattern", "Values": ["/old"]}],
        Actions=[{"Type": "redirect", "RedirectConfig": {"Path": "/api/new", "StatusCode": "HTTP_301"}}])
    assert len(elb.describe_rules(ListenerArn=larn)["Rules"]) == 2

    host = {"Host": lb["DNSName"]}
    r = requests.get(f"{mcle}/api/items", params={"a": "1"}, headers=host)
    assert r.status_code == 200, r.text
    assert r.headers["x-tg"] == tg
    assert r.json() == {"path": "/api/items", "method": "GET", "query": {"a": "1"}, "body": "",
                        "host": lb["DNSName"]}
    r = requests.post(f"{mcle}/api/upload", data=b"\x00\xff", headers={**host, "Content-Type": "application/octet-stream"})
    assert r.json()["body"] == "00ff"

    r = requests.get(f"{mcle}/elsewhere", headers=host)
    assert (r.status_code, r.text) == (404, "nothing here")
    r = requests.get(f"{mcle}/old", headers=host, allow_redirects=False)
    assert r.status_code == 301
    assert r.headers["location"] == f"http://{lb['DNSName']}/api/new"

    elb.deregister_targets(TargetGroupArn=tg, Targets=[{"Id": fn}])
    assert requests.get(f"{mcle}/api/items", headers=host).status_code == 503
    elb.delete_rule(RuleArn=rule["RuleArn"])
    assert len(elb.describe_rules(ListenerArn=larn)["Rules"]) == 1
    elb.delete_load_balancer(LoadBalancerArn=lb["LoadBalancerArn"])
    elb.delete_target_group(TargetGroupArn=tg)


def test_function_url(mcle, lam):
    lam.create_function(FunctionName="url-fn", Runtime="python3.12", Role=ROLE, Handler="app.handler",
                        Code={"ZipFile": zipped({"app.py": HANDLER})})
    cfg = lam.create_function_url_config(FunctionName="url-fn", AuthType="NONE")
    url = cfg["FunctionUrl"]
    assert url.startswith("https://") and ".lambda-url.us-east-1.on.aws" in url
    assert lam.get_function_url_config(FunctionName="url-fn")["AuthType"] == "NONE"
    lam.update_function_url_config(FunctionName="url-fn", Cors={"AllowOrigins": ["*"]})
    assert [c["FunctionUrl"] for c in lam.list_function_url_configs(FunctionName="url-fn")["FunctionUrlConfigs"]] == [url]

    host = {"Host": urlparse(url).hostname}
    r = requests.post(f"{mcle}/orders/7", data="hello", headers={**host, "Content-Type": "text/plain"})
    assert r.status_code == 201, r.text
    assert r.headers["x-fn"] == "url"
    assert "a=1" in r.headers["set-cookie"]
    assert r.json() == {"path": "/orders/7", "method": "POST", "body": "hello", "b64": False}
    r = requests.get(f"{mcle}/plain?x=1&x=2", headers=host)
    assert r.status_code == 200
    assert r.json() == {"plain": True, "q": {"x": "1,2"}}

    for method in ["POST", "PUT", "PATCH", "DELETE", "HEAD"]:
        for path in ["/", "/x/y"]:
            r = requests.request(method, f"{mcle}{path}", headers=host)
            assert r.status_code == 201, (method, path, r.text)
            if method != "HEAD":
                assert r.json()["method"] == method and r.json()["path"] == path

    lam.delete_function_url_config(FunctionName="url-fn")
    assert requests.get(f"{mcle}/", headers=host).status_code == 404
