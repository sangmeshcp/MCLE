# verifies(L2): aws/apigatewayv2: ImportApi, ReimportApi, ExportApi
# verifies(L2): aws/apigatewayv2: CreateRoutingRule, GetRoutingRule, ListRoutingRules, PutRoutingRule, DeleteRoutingRule
import json
import uuid

from test_aws_apigatewayv2 import Invoke, backend, client, code  # noqa: F401

SPEC = """
openapi: 3.0.1
info: {title: orders, version: "3"}
x-amazon-apigateway-cors: {allowOrigins: ["*"], allowMethods: [GET]}
paths:
  /orders/{id}:
    get:
      operationId: getOrder
      x-amazon-apigateway-integration:
        type: http_proxy
        uri: URI
        httpMethod: ANY
        payloadFormatVersion: "1.0"
  /secure:
    get:
      security: [{jwt: [orders.read]}]
      x-amazon-apigateway-integration:
        $ref: "#/components/x-amazon-apigateway-integrations/shared"
components:
  x-amazon-apigateway-integrations:
    shared: {type: http_proxy, uri: URI, httpMethod: ANY, payloadFormatVersion: "1.0"}
  securitySchemes:
    jwt:
      type: oauth2
      flows: {}
      x-amazon-apigateway-authorizer:
        type: jwt
        identitySource: $request.header.Authorization
        jwtConfiguration: {issuer: "http://localhost:1/issuer", audience: [a]}
"""


def test_import_and_export(mcle, backend):
    gw = client(mcle, "apigatewayv2")
    body = SPEC.replace("URI", f"{backend}/x")
    api = gw.import_api(Body=body)
    at = dict(ApiId=api["ApiId"])
    assert api["Name"] == "orders" and api["Version"] == "3" and api["CorsConfiguration"]["AllowMethods"] == ["GET"]
    routes = {r["RouteKey"]: r for r in gw.get_routes(**at)["Items"]}
    assert set(routes) == {"GET /orders/{id}", "GET /secure"}
    assert routes["GET /secure"]["AuthorizationScopes"] == ["orders.read"]
    gw.create_stage(**at, StageName="$default", AutoDeploy=True)
    invoke = Invoke(mcle, api["ApiId"])
    assert invoke("GET", "/orders/1").status_code == 203
    assert invoke("GET", "/secure").status_code == 401

    out = gw.export_api(**at, OutputType="JSON", Specification="OAS30")
    exported = json.loads(out["body"].read())
    assert set(exported["paths"]) == {"/orders/{id}", "/secure"}
    copy = gw.import_api(Body=json.dumps(exported))
    assert {r["RouteKey"] for r in gw.get_routes(ApiId=copy["ApiId"])["Items"]} == set(routes)
    plain = gw.export_api(**at, OutputType="YAML", Specification="OAS30", IncludeExtensions=False, StageName="$default")
    assert b"x-amazon" not in plain["body"].read()

    one = {"openapi": "3.0.1", "info": {"title": "renamed"}, "paths": {"/only": {"get": {}}}}
    assert gw.reimport_api(**at, Body=json.dumps(one))["Name"] == "renamed"
    assert [r["RouteKey"] for r in gw.get_routes(**at)["Items"]] == ["GET /only"]
    assert [s["StageName"] for s in gw.get_stages(**at)["Items"]] == ["$default"]

    strange = {**one, "x-amazon-apigateway-request-validators": {}}
    assert code(lambda: gw.import_api(Body=json.dumps(strange))) == "BadRequestException"
    assert code(lambda: gw.import_api(Body="openapi: 2")) == "BadRequestException"
    for a in (api, copy):
        gw.delete_api(ApiId=a["ApiId"])


def test_routing_rules(mcle):
    gw = client(mcle, "apigatewayv2")
    api = gw.create_api(Name="r", ProtocolType="HTTP")["ApiId"]
    gw.create_stage(ApiId=api, StageName="live")
    name = f"r-{uuid.uuid4().hex[:6]}.example.com"
    gw.create_domain_name(DomainName=name, DomainNameConfigurations=[{"CertificateArn": "arn:aws:acm:us-east-1:000000000000:certificate/c"}])
    rule = dict(DomainName=name, Priority=10, Conditions=[{"MatchBasePaths": {"AnyOf": ["a"]}}],
                Actions=[{"InvokeApi": {"ApiId": api, "Stage": "live"}}])
    rid = gw.create_routing_rule(**rule)["RoutingRuleId"]
    assert code(lambda: gw.create_routing_rule(**rule)) == "ConflictException"
    assert code(lambda: gw.create_routing_rule(**{**rule, "Priority": 11, "Actions": [{"InvokeApi": {"ApiId": api, "Stage": "no"}}]})) == "NotFoundException"
    gw.create_routing_rule(**{**rule, "Priority": 5})
    assert [r["Priority"] for r in gw.list_routing_rules(DomainName=name)["RoutingRules"]] == [5, 10]
    assert gw.put_routing_rule(**{**rule, "Priority": 20}, RoutingRuleId=rid)["Priority"] == 20
    assert gw.get_routing_rule(DomainName=name, RoutingRuleId=rid)["Priority"] == 20
    gw.delete_routing_rule(DomainName=name, RoutingRuleId=rid)
    assert code(lambda: gw.get_routing_rule(DomainName=name, RoutingRuleId=rid)) == "NotFoundException"
    gw.delete_domain_name(DomainName=name)
    gw.delete_api(ApiId=api)
