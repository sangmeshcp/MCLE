# verifies(L2): aws/apigateway: CreateRestApi, GetRestApi, GetRestApis, UpdateRestApi, DeleteRestApi
# verifies(L2): aws/apigateway: CreateResource, GetResource, GetResources, UpdateResource, DeleteResource
# verifies(L2): aws/apigateway: PutMethod, GetMethod, UpdateMethod, DeleteMethod
# verifies(L2): aws/apigateway: PutIntegration, GetIntegration, UpdateIntegration, DeleteIntegration
# verifies(L2): aws/apigateway: PutMethodResponse, GetMethodResponse, UpdateMethodResponse, DeleteMethodResponse
# verifies(L2): aws/apigateway: PutIntegrationResponse, GetIntegrationResponse, UpdateIntegrationResponse, DeleteIntegrationResponse
# verifies(L2): aws/apigateway: CreateDeployment, GetDeployment, GetDeployments, UpdateDeployment, DeleteDeployment
# verifies(L2): aws/apigateway: CreateStage, GetStage, GetStages, UpdateStage, DeleteStage
# verifies(L2): aws/apigateway: CreateAuthorizer, GetAuthorizer, GetAuthorizers, UpdateAuthorizer, DeleteAuthorizer
# verifies(L2): aws/apigateway: CreateApiKey, GetApiKey, GetApiKeys, UpdateApiKey, DeleteApiKey
# verifies(L2): aws/apigateway: CreateUsagePlan, GetUsagePlan, GetUsagePlans, UpdateUsagePlan, DeleteUsagePlan
# verifies(L2): aws/apigateway: CreateUsagePlanKey, GetUsagePlanKey, GetUsagePlanKeys, DeleteUsagePlanKey
# verifies(L2): aws/apigateway: GetTags, TagResource, UntagResource
import json
import uuid

import pytest
import requests
from botocore.exceptions import ClientError

from conftest import start
from test_aws_apigatewayv2 import Invoke, backend, client, code, function, new_functions_removed  # noqa: F401

ECHO = """
import json

def handler(event, context):
    return {"statusCode": 200, "headers": {"x-fn": "echo"}, "body": json.dumps(event)}
"""

ITEMS = """
import json, os
import boto3

def handler(event, context):
    db = boto3.client("dynamodb", endpoint_url=os.environ["AWS_ENDPOINT_URL"])
    if event["httpMethod"] == "POST":
        item = json.loads(event["body"])
        db.put_item(TableName=os.environ["TABLE"], Item={"id": {"S": item["id"]}, "name": {"S": item["name"]}})
        return {"statusCode": 201, "body": item["id"]}
    got = db.get_item(TableName=os.environ["TABLE"], Key={"id": {"S": event["pathParameters"]["id"]}})
    return {"statusCode": 200, "body": json.dumps({"name": got["Item"]["name"]["S"]})}
"""

AUTHORIZER = """
def handler(event, context):
    token = event.get("authorizationToken") or event["headers"].get("x-token", "")
    if token == "boom":
        raise Exception("broken")
    if token == "nobody":
        raise Exception("Unauthorized")
    effect = "Allow" if token == "yes" else "Deny"
    return {"principalId": "me", "context": {"n": 1},
            "policyDocument": {"Version": "2012-10-17", "Statement": [
                {"Effect": effect, "Action": "execute-api:Invoke", "Resource": event["methodArn"]}]}}
"""


def invoke_arn(fn):
    return f"arn:aws:apigateway:us-east-1:lambda:path/2015-03-31/functions/{fn}/invocations"


def allow(lam, fn, source="*"):
    lam.add_permission(FunctionName=fn, StatementId=f"rest-{uuid.uuid4().hex[:8]}", Action="lambda:InvokeFunction",
                       Principal="apigateway.amazonaws.com", SourceArn=source)


class Api:
    """A REST API under construction."""

    def __init__(self, gw, **kw):
        self.gw = gw
        api = gw.create_rest_api(name=f"rest-{uuid.uuid4().hex[:6]}", **kw)
        self.id, self.root = api["id"], api["rootResourceId"]

    def resource(self, part, parent=None):
        return self.gw.create_resource(restApiId=self.id, parentId=parent or self.root, pathPart=part)["id"]

    def method(self, rid, verb, integration, method=None):
        at = dict(restApiId=self.id, resourceId=rid, httpMethod=verb)
        self.gw.put_method(**at, **{"authorizationType": "NONE", **(method or {})})
        self.gw.put_integration(**at, **integration)

    def lambda_method(self, rid, verb, fn, **method):
        self.method(rid, verb, dict(type="AWS_PROXY", integrationHttpMethod="POST", uri=invoke_arn(fn)), method)

    def deploy(self, stage="prod", **kw):
        return self.gw.create_deployment(restApiId=self.id, stageName=stage, **kw)["id"]


@pytest.fixture
def aws(mcle):
    with new_functions_removed(mcle) as lam:
        yield client(mcle, "apigateway"), lam


def patch(path, value=None, op="replace"):
    return {"op": op, "path": path, **({} if value is None else {"value": value})}


def test_control_plane(aws):
    gw, _ = aws
    api = Api(gw, description="d", tags={"a": "1"})
    at = dict(restApiId=api.id)
    assert gw.get_rest_api(**at)["endpointConfiguration"]["types"] == ["EDGE"]
    assert api.id in [a["id"] for a in gw.get_rest_apis()["items"]]
    updated = gw.update_rest_api(**at, patchOperations=[patch("/description", "new"),
                                                        patch("/binaryMediaTypes/image~1png", op="add")])
    assert updated["description"] == "new" and updated["binaryMediaTypes"] == ["image/png"]

    items = api.resource("items")
    item = api.resource("{id}", items)
    assert gw.get_resource(**at, resourceId=item)["path"] == "/items/{id}"
    assert code(lambda: gw.create_resource(**at, parentId=items, pathPart="{other}")) == "ConflictException"
    assert gw.update_resource(**at, resourceId=items, patchOperations=[patch("/pathPart", "things")])["path"] == "/things"
    assert [r["path"] for r in gw.get_resources(**at)["items"]] == ["/", "/things", "/things/{id}"]

    m = dict(at, resourceId=item, httpMethod="GET")
    assert gw.put_method(**m, authorizationType="NONE")["httpMethod"] == "GET"
    assert gw.update_method(**m, patchOperations=[patch("/apiKeyRequired", "true")])["apiKeyRequired"] is True
    gw.put_integration(**m, type="MOCK", requestTemplates={"application/json": '{"statusCode": 200}'})
    assert gw.get_integration(**m)["type"] == "MOCK"
    assert gw.update_integration(**m, patchOperations=[patch("/timeoutInMillis", "100")])["timeoutInMillis"] == 100
    assert "methodIntegration" in gw.get_method(**m)
    assert gw.get_resources(**at, embed=["methods"])["items"][-1]["resourceMethods"]["GET"]["httpMethod"] == "GET"

    r = dict(m, statusCode="200")
    gw.put_method_response(**r, responseParameters={"method.response.header.x-a": False})
    assert gw.update_method_response(**r, patchOperations=[patch("/responseParameters/method.response.header.x-b", "false", "add")])["responseParameters"].keys() == {"method.response.header.x-a", "method.response.header.x-b"}
    assert gw.get_method_response(**r)["statusCode"] == "200"
    gw.put_integration_response(**r, responseTemplates={"application/json": "{}"})
    assert gw.update_integration_response(**r, patchOperations=[patch("/selectionPattern", "200")])["selectionPattern"] == "200"
    assert gw.get_integration_response(**r)["responseTemplates"] == {"application/json": "{}"}

    d = gw.create_deployment(**at, description="one")["id"]
    assert gw.get_deployment(**at, deploymentId=d)["description"] == "one"
    assert gw.update_deployment(**at, deploymentId=d, patchOperations=[patch("/description", "two")])["description"] == "two"
    assert [x["id"] for x in gw.get_deployments(**at)["items"]] == [d]
    s = dict(at, stageName="dev")
    gw.create_stage(**s, deploymentId=d, variables={"a": "1"})
    assert gw.update_stage(**s, patchOperations=[patch("/variables/b", "2"), patch("/description", "s")])["variables"] == {"a": "1", "b": "2"}
    assert gw.get_stage(**s)["description"] == "s"
    assert [x["stageName"] for x in gw.get_stages(**at)["item"]] == ["dev"]
    assert code(lambda: gw.delete_deployment(**at, deploymentId=d)) == "BadRequestException"

    fn = "arn:aws:lambda:us-east-1:000000000000:function:auth"
    a = gw.create_authorizer(**at, name="t", type="TOKEN", authorizerUri=invoke_arn(fn))["id"]
    assert gw.get_authorizer(**at, authorizerId=a)["identitySource"] == "method.request.header.Authorization"
    assert gw.update_authorizer(**at, authorizerId=a, patchOperations=[patch("/name", "u")])["name"] == "u"
    assert [x["id"] for x in gw.get_authorizers(**at)["items"]] == [a]

    arn = f"arn:aws:apigateway:us-east-1::/restapis/{api.id}"
    gw.tag_resource(resourceArn=arn, tags={"b": "2"})
    assert gw.get_tags(resourceArn=arn)["tags"] == {"a": "1", "b": "2"}
    gw.untag_resource(resourceArn=arn, tagKeys=["a"])
    assert gw.get_tags(resourceArn=arn)["tags"] == {"b": "2"}
    gw.tag_resource(resourceArn=f"{arn}/stages/dev", tags={"s": "1"})
    assert gw.get_stage(**s)["tags"] == {"s": "1"}

    gw.delete_authorizer(**at, authorizerId=a)
    gw.delete_integration_response(**r)
    gw.delete_method_response(**r)
    gw.delete_integration(**m)
    gw.delete_method(**m)
    assert code(lambda: gw.get_method(**m)) == "NotFoundException"
    gw.delete_stage(**s)
    gw.delete_deployment(**at, deploymentId=d)
    gw.delete_resource(**at, resourceId=items)
    assert len(gw.get_resources(**at)["items"]) == 1
    gw.delete_rest_api(**at)
    assert code(lambda: gw.get_rest_api(**at)) == "NotFoundException"


def test_unsupported_options_are_rejected(aws):
    gw, _ = aws
    assert code(lambda: gw.create_rest_api(name="p", endpointConfiguration={"types": ["PRIVATE"]})) == "BadRequestException"
    api = Api(gw)
    m = dict(restApiId=api.id, resourceId=api.root, httpMethod="GET")
    assert code(lambda: gw.put_method(**m, authorizationType="AWS_IAM")) == "BadRequestException"
    gw.put_method(**m, authorizationType="NONE")
    for kw in [
        dict(type="HTTP", integrationHttpMethod="GET", uri="http://localhost/"),
        dict(type="AWS", integrationHttpMethod="POST", uri="arn:aws:apigateway:us-east-1:s3:path/b"),
        dict(type="MOCK", requestTemplates={"application/json": '#set($a = 1){"statusCode": 200}'}),
        dict(type="HTTP_PROXY", integrationHttpMethod="GET", uri="http://example.com/"),
        dict(type="HTTP_PROXY", integrationHttpMethod="GET", uri="http://localhost/", connectionType="VPC_LINK", connectionId="v"),
    ]:
        assert code(lambda: gw.put_integration(**m, **kw)) == "BadRequestException", kw
    assert code(lambda: gw.create_usage_plan(name="p", quota={"limit": 1, "period": "DAY"})) == "BadRequestException"


def test_api_to_lambda_to_dynamodb(mcle, aws):
    gw, lam = aws
    db = client(mcle, "dynamodb")
    table = f"rest-{uuid.uuid4().hex[:6]}"
    db.create_table(TableName=table, BillingMode="PAY_PER_REQUEST", KeySchema=[{"AttributeName": "id", "KeyType": "HASH"}],
                    AttributeDefinitions=[{"AttributeName": "id", "AttributeType": "S"}])
    fn = function(lam, ITEMS, env={"TABLE": table})
    allow(lam, fn)
    api = Api(gw)
    items = api.resource("items")
    api.lambda_method(items, "POST", fn)
    api.lambda_method(api.resource("{id}", items), "GET", fn)
    api.deploy()
    invoke = Invoke(mcle, api.id)
    r = invoke("POST", "/prod/items", json={"id": "1", "name": "tea"})
    assert (r.status_code, r.text) == (201, "1"), r.text
    assert invoke("GET", "/prod/items/1").json() == {"name": "tea"}
    r = invoke("GET", "/prod/none")
    assert (r.status_code, r.json()) == (403, {"message": "Missing Authentication Token"})
    assert invoke("GET", "/other/items/1").json() == {"message": "Forbidden"}


def test_proxy_event_and_deployment_snapshot(mcle, aws):
    gw, lam = aws
    fn = function(lam, ECHO)
    allow(lam, fn)
    api = Api(gw, binaryMediaTypes=["application/octet-stream"])
    api.lambda_method(api.resource("{proxy+}"), "ANY", fn)
    api.deploy(variables={"v": "1"})
    invoke = Invoke(mcle, api.id)
    e = invoke("PUT", "/prod/a/b?q=1&q=2", json={"k": 1}).json()
    assert (e["resource"], e["path"], e["httpMethod"]) == ("/{proxy+}", "/a/b", "PUT")
    assert e["pathParameters"] == {"proxy": "a/b"} and e["multiValueQueryStringParameters"] == {"q": ["1", "2"]}
    assert e["requestContext"]["path"] == "/prod/a/b" and e["stageVariables"] == {"v": "1"}
    assert e["isBase64Encoded"] is False and json.loads(e["body"]) == {"k": 1}
    b = invoke("POST", "/prod/x", data=b"\x00\xff", headers={"Content-Type": "application/octet-stream"}).json()
    assert (b["body"], b["isBase64Encoded"]) == ("AP8=", True)
    api.lambda_method(api.resource("later"), "GET", fn)
    assert invoke("GET", "/prod/later").json()["resource"] == "/{proxy+}"
    api.deploy()
    assert invoke("GET", "/prod/later").json()["resource"] == "/later"
    r = requests.get(f"{mcle}/prod/later", headers={"Host": f"{api.id}.execute-api.localhost"})
    assert r.status_code == 200


def test_mock_and_http_proxy(mcle, aws, backend):  # noqa: F811
    gw, _ = aws
    api = Api(gw)
    cors = api.resource("cors")
    at = dict(restApiId=api.id, resourceId=cors, httpMethod="OPTIONS")
    api.method(cors, "OPTIONS", {"type": "MOCK", "requestTemplates": {"application/json": '{"statusCode": 200}'}})
    gw.put_method_response(**at, statusCode="200", responseParameters={"method.response.header.Access-Control-Allow-Origin": False})
    gw.put_integration_response(**at, statusCode="200", responseTemplates={"application/json": '{"ok": true}'},
                                responseParameters={"method.response.header.Access-Control-Allow-Origin": "'*'"})
    proxy = api.resource("{proxy+}", api.resource("web"))
    api.method(proxy, "ANY", {"type": "HTTP_PROXY", "integrationHttpMethod": "ANY", "uri": backend + "/base/{proxy}",
                              "requestParameters": {"integration.request.path.proxy": "method.request.path.proxy",
                                                    "integration.request.header.x-test": "'fixed'"}},
               {"requestParameters": {"method.request.path.proxy": True}})
    api.deploy()
    invoke = Invoke(mcle, api.id)
    r = invoke("OPTIONS", "/prod/cors")
    assert (r.status_code, r.json(), r.headers["access-control-allow-origin"]) == (200, {"ok": True}, "*"), r.text
    r = invoke("POST", "/prod/web/a/b?c=d", data="hi")
    assert r.status_code == 203 and r.headers["x-backend"] == "1", r.text
    got = r.json()
    assert (got["method"], got["path"], got["body"], got["x"]) == ("POST", "/base/a/b?c=d", "hi", "fixed")


def test_authorizers(mcle, aws):
    gw, lam = aws
    fn, authz = function(lam, ECHO), function(lam, AUTHORIZER)
    allow(lam, fn)
    allow(lam, authz)
    api = Api(gw)
    token = gw.create_authorizer(restApiId=api.id, name="t", type="TOKEN", authorizerUri=invoke_arn(authz))["id"]
    request = gw.create_authorizer(restApiId=api.id, name="r", type="REQUEST", authorizerUri=invoke_arn(authz),
                                   identitySource="method.request.header.x-token")["id"]
    for part, auth in [("token", token), ("request", request)]:
        api.lambda_method(api.resource(part), "GET", fn, authorizationType="CUSTOM", authorizerId=auth)
    api.deploy()
    invoke = Invoke(mcle, api.id)
    for path, header in [("/prod/token", "Authorization"), ("/prod/request", "x-token")]:
        assert invoke("GET", path).status_code == 401
        assert invoke("GET", path, headers={header: "nobody"}).status_code == 401
        assert invoke("GET", path, headers={header: "boom"}).status_code == 500
        r = invoke("GET", path, headers={header: "no"})
        assert r.status_code == 403 and "explicit deny" in r.json()["Message"]
        r = invoke("GET", path, headers={header: "yes"})
        assert r.status_code == 200, r.text
        assert r.json()["requestContext"]["authorizer"] == {"n": "1", "principalId": "me"}


def test_api_keys_and_usage_plans(mcle, aws):
    gw, lam = aws
    fn = function(lam, ECHO)
    allow(lam, fn)
    api = Api(gw)
    api.lambda_method(api.resource("k"), "GET", fn, apiKeyRequired=True)
    api.deploy()
    invoke = Invoke(mcle, api.id)
    key = gw.create_api_key(name=f"k-{uuid.uuid4().hex[:6]}", enabled=True)
    value = {"x-api-key": key["value"]}
    assert "value" not in gw.get_api_key(apiKey=key["id"])
    assert gw.get_api_key(apiKey=key["id"], includeValue=True)["value"] == key["value"]
    assert key["id"] in [k["id"] for k in gw.get_api_keys()["items"]]
    assert invoke("GET", "/prod/k", headers=value).status_code == 403
    plan = gw.create_usage_plan(name="plan")["id"]
    gw.update_usage_plan(usagePlanId=plan, patchOperations=[patch("/apiStages", f"{api.id}:prod", "add")])
    assert gw.get_usage_plan(usagePlanId=plan)["apiStages"] == [{"apiId": api.id, "stage": "prod"}]
    gw.create_usage_plan_key(usagePlanId=plan, keyId=key["id"], keyType="API_KEY")
    assert gw.get_usage_plan_key(usagePlanId=plan, keyId=key["id"])["value"] == key["value"]
    assert [k["id"] for k in gw.get_usage_plan_keys(usagePlanId=plan)["items"]] == [key["id"]]
    assert plan in [p["id"] for p in gw.get_usage_plans(keyId=key["id"])["items"]]
    r = invoke("GET", "/prod/k", headers=value)
    assert r.status_code == 200 and r.json()["requestContext"]["identity"]["apiKey"] == key["value"], r.text
    assert invoke("GET", "/prod/k").status_code == 403
    gw.update_api_key(apiKey=key["id"], patchOperations=[patch("/enabled", "false")])
    assert invoke("GET", "/prod/k", headers=value).status_code == 403

    gw.delete_usage_plan_key(usagePlanId=plan, keyId=key["id"])
    assert code(lambda: gw.delete_usage_plan(usagePlanId=plan)) == "BadRequestException"
    gw.update_usage_plan(usagePlanId=plan, patchOperations=[patch("/apiStages", f"{api.id}:prod", "remove")])
    gw.delete_usage_plan(usagePlanId=plan)
    gw.delete_api_key(apiKey=key["id"])
    assert code(lambda: gw.get_api_key(apiKey=key["id"])) == "NotFoundException"


@pytest.fixture(scope="module")
def enforcing():
    yield from start({"MCLE_IAM": "enforce"})


def test_iam_enforce(enforcing):
    gw, lam, iam = (client(enforcing, n) for n in ["apigateway", "lambda", "iam"])
    fn = function(lam, ECHO)
    api = Api(gw)
    api.lambda_method(api.resource("hello"), "GET", fn)
    api.deploy()
    invoke = Invoke(enforcing, api.id)
    assert invoke("GET", "/prod/hello").status_code == 500
    allow(lam, fn, f"arn:aws:execute-api:us-east-1:000000000000:{api.id}/*/GET/hello")
    assert invoke("GET", "/prod/hello").status_code == 200

    iam.create_user(UserName="rest-ro")
    iam.put_user_policy(UserName="rest-ro", PolicyName="p", PolicyDocument=json.dumps({"Version": "2012-10-17", "Statement": [
        {"Effect": "Allow", "Action": "apigateway:GET", "Resource": f"arn:aws:apigateway:us-east-1::/restapis/{api.id}*"}]}))
    key = iam.create_access_key(UserName="rest-ro")["AccessKey"]
    ro = client(enforcing, "apigateway", aws_access_key_id=key["AccessKeyId"], aws_secret_access_key=key["SecretAccessKey"])
    assert ro.get_rest_api(restApiId=api.id)["id"] == api.id
    assert code(lambda: ro.delete_rest_api(restApiId=api.id)) == "AccessDeniedException"
    assert code(lambda: ro.create_rest_api(name="x")) == "AccessDeniedException"
