# verifies(L2): aws/apigateway: ImportRestApi, PutRestApi, GetExport, TestInvokeMethod
# verifies(L2): aws/apigateway: CreateDocumentationPart, GetDocumentationPart, GetDocumentationParts, UpdateDocumentationPart, DeleteDocumentationPart, ImportDocumentationParts
# verifies(L2): aws/apigateway: CreateDocumentationVersion, GetDocumentationVersion, GetDocumentationVersions, UpdateDocumentationVersion, DeleteDocumentationVersion
# verifies(L2): aws/apigateway: PutGatewayResponse, GetGatewayResponse, GetGatewayResponses, UpdateGatewayResponse, DeleteGatewayResponse
# verifies(L2): aws/apigateway: GenerateClientCertificate, GetClientCertificate, GetClientCertificates, UpdateClientCertificate, DeleteClientCertificate
# verifies(L2): aws/apigateway: GetAccount, UpdateAccount, GetUsage, ImportApiKeys
import datetime
import json
import uuid

from test_aws_apigateway import ECHO, Api, allow, aws, invoke_arn, patch  # noqa: F401
from test_aws_apigatewayv2 import Invoke, code, function

SPEC = """
openapi: 3.0.1
info:
  title: pets
  version: "2"
paths:
  /pets/{id}:
    parameters:
      - {name: id, in: path, required: true, schema: {type: string}}
    get:
      operationId: getPet
      responses:
        "200": {description: ok}
      x-amazon-apigateway-integration:
        type: mock
        requestTemplates:
          application/json: '{"statusCode": 200}'
        responses:
          default:
            statusCode: "200"
            responseTemplates:
              application/json: '{"pet": 1}'
  /pets:
    post:
      security: [{key: []}]
      x-amazon-apigateway-request-validator: body
      requestBody:
        content:
          application/json:
            schema: {$ref: "#/components/schemas/Pet"}
      responses:
        "200": {description: ok}
      x-amazon-apigateway-integration:
        type: mock
        requestTemplates:
          application/json: '{"statusCode": 200}'
        responses:
          default: {statusCode: "200"}
components:
  securitySchemes:
    key: {type: apiKey, name: x-api-key, in: header}
  schemas:
    Pet: {type: object, required: [name], properties: {name: {type: string}}}
x-amazon-apigateway-request-validators:
  body: {validateRequestBody: true, validateRequestParameters: false}
x-amazon-apigateway-gateway-responses:
  BAD_REQUEST_BODY:
    statusCode: 422
    responseParameters:
      gatewayresponse.header.x-why: "'schema'"
    responseTemplates:
      application/json: '{"error": $context.error.messageString}'
"""


def test_import_export_and_gateway_responses(mcle, aws):
    gw, _ = aws
    api = gw.import_rest_api(body=SPEC.encode())
    at = dict(restApiId=api["id"])
    assert api["name"] == "pets" and api["version"] == "2"
    resources = {r["path"]: r for r in gw.get_resources(**at, embed=["methods"])["items"]}
    assert set(resources) == {"/", "/pets", "/pets/{id}"}
    assert resources["/pets"]["resourceMethods"]["POST"]["apiKeyRequired"] is True
    assert "Pet" in [m["name"] for m in gw.get_models(**at)["items"]]
    assert gw.get_gateway_response(**at, responseType="BAD_REQUEST_BODY")["statusCode"] == "422"

    gw.create_deployment(**at, stageName="prod")
    invoke = Invoke(mcle, api["id"])
    got = invoke("GET", "/prod/pets/7")
    assert got.status_code == 200 and got.json() == {"pet": 1}

    key = gw.create_api_key(name="k", enabled=True)
    plan = gw.create_usage_plan(name=f"p-{uuid.uuid4().hex[:6]}", apiStages=[{"apiId": api["id"], "stage": "prod"}])["id"]
    gw.create_usage_plan_key(usagePlanId=plan, keyId=key["id"], keyType="API_KEY")
    headers = {"x-api-key": key["value"], "content-type": "application/json"}
    assert invoke("POST", "/prod/pets", headers=headers, data='{"name": "a"}').status_code == 200
    bad = invoke("POST", "/prod/pets", headers=headers, data="{}")
    assert bad.status_code == 422 and bad.headers["x-why"] == "schema"
    assert bad.json() == {"error": "Invalid request body"}

    today = datetime.datetime.now(datetime.timezone.utc).date().isoformat()
    usage = gw.get_usage(usagePlanId=plan, startDate=today, endDate=today)
    assert usage["items"] == {key["id"]: [[2, 0]]}

    for kind in ("swagger", "oas30"):
        out = gw.get_export(**at, stageName="prod", exportType=kind, parameters={"extensions": "integrations"})
        exported = json.loads(out["body"].read())
        assert set(exported["paths"]) == {"/pets", "/pets/{id}"}
        assert exported["paths"]["/pets/{id}"]["get"]["x-amazon-apigateway-integration"]["type"] == "mock"
    again = gw.import_rest_api(body=json.dumps(exported).encode())
    assert {r["path"] for r in gw.get_resources(restApiId=again["id"])["items"]} == set(resources)

    one = {"swagger": "2.0", "info": {"title": "x"}, "paths": {"/only": {"get": {"responses": {}}}}}
    gw.put_rest_api(**at, mode="merge", body=json.dumps(one).encode())
    assert len(gw.get_resources(**at)["items"]) == 4
    gw.put_rest_api(**at, mode="overwrite", body=json.dumps(one).encode())
    assert {r["path"] for r in gw.get_resources(**at)["items"]} == {"/", "/only"}
    assert gw.get_rest_api(**at)["name"] == "x"

    strange = {**one, "x-amazon-apigateway-policy": {}}
    assert code(lambda: gw.import_rest_api(body=json.dumps(strange).encode())) == "BadRequestException"
    assert code(lambda: gw.import_rest_api(body=b"not: [valid")) == "BadRequestException"


def test_gateway_response_operations(aws):
    gw, _ = aws
    api = Api(gw)
    at = dict(restApiId=api.id)
    r = dict(at, responseType="DEFAULT_4XX")
    assert gw.get_gateway_response(**r)["defaultResponse"] is True
    assert len(gw.get_gateway_responses(**at)["items"]) >= 20
    assert gw.put_gateway_response(**r, statusCode="404")["defaultResponse"] is False
    assert gw.update_gateway_response(**r, patchOperations=[patch("/statusCode", "410")])["statusCode"] == "410"
    assert code(lambda: gw.put_gateway_response(**r, responseTemplates={"application/json": "$util.x"})) == "BadRequestException"
    gw.delete_gateway_response(**r)
    assert code(lambda: gw.delete_gateway_response(**r)) == "NotFoundException"


def test_documentation(aws):
    gw, _ = aws
    api = Api(gw)
    at = dict(restApiId=api.id)
    part = gw.create_documentation_part(**at, location={"type": "API"}, properties='{"description": "a"}')["id"]
    assert code(lambda: gw.create_documentation_part(**at, location={"type": "API"}, properties="{}")) == "ConflictException"
    assert code(lambda: gw.create_documentation_part(**at, location={"type": "MODEL"}, properties="{}")) == "BadRequestException"
    p = dict(at, documentationPartId=part)
    assert gw.update_documentation_part(**p, patchOperations=[patch("/properties", '{"description": "b"}')])
    assert json.loads(gw.get_documentation_part(**p)["properties"]) == {"description": "b"}
    body = {"x-amazon-apigateway-documentation": {"documentationParts": [
        {"location": {"type": "METHOD", "path": "/", "method": "GET"}, "properties": {"summary": "s"}}]}}
    assert len(gw.import_documentation_parts(**at, body=json.dumps(body).encode())["ids"]) == 1
    assert len(gw.get_documentation_parts(**at)["items"]) == 2
    assert len(gw.get_documentation_parts(**at, type="METHOD")["items"]) == 1

    v = dict(at, documentationVersion="v1")
    gw.create_documentation_version(**v, description="one")
    assert gw.get_documentation_version(**v)["description"] == "one"
    assert gw.update_documentation_version(**v, patchOperations=[patch("/description", "two")])["description"] == "two"
    assert [x["version"] for x in gw.get_documentation_versions(**at)["items"]] == ["v1"]
    gw.delete_documentation_version(**v)
    gw.delete_documentation_part(**p)
    assert code(lambda: gw.get_documentation_part(**p)) == "NotFoundException"


def test_certificates_account_and_keys(aws):
    gw, _ = aws
    cert = gw.generate_client_certificate(description="d")
    cid = cert["clientCertificateId"]
    assert "BEGIN CERTIFICATE" in cert["pemEncodedCertificate"]
    assert cid in [c["clientCertificateId"] for c in gw.get_client_certificates()["items"]]
    assert gw.update_client_certificate(clientCertificateId=cid, patchOperations=[patch("/description", "e")])["description"] == "e"
    gw.delete_client_certificate(clientCertificateId=cid)
    assert code(lambda: gw.get_client_certificate(clientCertificateId=cid)) == "NotFoundException"

    role = "arn:aws:iam::000000000000:role/logs"
    gw.update_account(patchOperations=[patch("/cloudwatchRoleArn", role)])
    assert gw.get_account()["cloudwatchRoleArn"] == role

    value = uuid.uuid4().hex
    csv = f'name,key,description,enabled\n"a, b",{value},"say ""hi""",true\n'
    ids = gw.import_api_keys(body=csv.encode(), format="csv")["ids"]
    got = gw.get_api_key(apiKey=ids[0], includeValue=True)
    assert (got["name"], got["value"], got["description"], got["enabled"]) == ("a, b", value, 'say "hi"', True)
    assert code(lambda: gw.import_api_keys(body=csv.encode(), format="csv")) == "ConflictException"
    gw.delete_api_key(apiKey=ids[0])


def test_invoke_method(mcle, aws):
    gw, lam = aws
    fn = function(lam, ECHO)
    allow(lam, fn)
    api = Api(gw)
    item = api.resource("{id}")
    api.lambda_method(item, "GET", fn)
    out = gw.test_invoke_method(restApiId=api.id, resourceId=item, httpMethod="GET",
                                pathWithQueryString="/42?q=1", headers={"x-a": "b"})
    assert out["status"] == 200 and out["headers"]["x-fn"] == "echo"
    event = json.loads(out["body"])
    assert event["pathParameters"] == {"id": "42"} and event["queryStringParameters"] == {"q": "1"}
    assert event["headers"]["x-a"] == "b"
    assert gw.get_deployments(restApiId=api.id)["items"] == []
    assert gw.get_stages(restApiId=api.id)["item"] == []
    assert code(lambda: gw.test_invoke_method(restApiId=api.id, resourceId=api.root, httpMethod="GET")) == "NotFoundException"
