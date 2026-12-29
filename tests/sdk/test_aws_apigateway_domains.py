# verifies(L2): aws/apigateway: CreateDomainName, GetDomainName, GetDomainNames, UpdateDomainName, DeleteDomainName
# verifies(L2): aws/apigateway: CreateBasePathMapping, GetBasePathMapping, GetBasePathMappings, UpdateBasePathMapping, DeleteBasePathMapping
# verifies(L2): aws/apigateway: CreateVpcLink, GetVpcLink, GetVpcLinks, UpdateVpcLink, DeleteVpcLink
# verifies(L2): aws/apigateway: CreateModel, GetModel, GetModels, UpdateModel, DeleteModel
# verifies(L2): aws/apigateway: CreateRequestValidator, GetRequestValidator, GetRequestValidators, UpdateRequestValidator, DeleteRequestValidator
# verifies(L2): aws/apigatewayv2: CreateDomainName, GetDomainName, GetDomainNames, UpdateDomainName, DeleteDomainName
# verifies(L2): aws/apigatewayv2: CreateApiMapping, GetApiMapping, GetApiMappings, UpdateApiMapping, DeleteApiMapping
# verifies(L2): aws/apigatewayv2: CreateVpcLink, GetVpcLink, GetVpcLinks, UpdateVpcLink, DeleteVpcLink
import json

import pytest
import requests
from botocore.exceptions import ClientError

from conftest import start
from test_aws_cloudformation import client, code, message

CERT = "arn:aws:acm:us-east-1:000000000000:certificate/abc"


def mock_api(gw, **method):
    api = gw.create_rest_api(name="d")["id"]
    root = gw.get_resources(restApiId=api)["items"][0]["id"]
    rid = gw.create_resource(restApiId=api, parentId=root, pathPart="things")["id"]
    method.setdefault("authorizationType", "NONE")
    gw.put_method(restApiId=api, resourceId=rid, httpMethod="POST", **method)
    gw.put_integration(restApiId=api, resourceId=rid, httpMethod="POST", type="MOCK",
                       requestTemplates={"application/json": '{"statusCode": 200}'})
    gw.put_method_response(restApiId=api, resourceId=rid, httpMethod="POST", statusCode="200")
    gw.put_integration_response(restApiId=api, resourceId=rid, httpMethod="POST", statusCode="200")
    return api, rid


def test_rest_domains_mappings_and_links(mcle):
    gw = client(mcle, "apigateway")
    api, _ = mock_api(gw)
    gw.create_deployment(restApiId=api, stageName="prod")

    d = gw.create_domain_name(domainName="rest.example.com", regionalCertificateArn=CERT,
                              endpointConfiguration={"types": ["REGIONAL"]}, tags={"a": "1"})
    assert d["regionalDomainName"].endswith(".execute-api.us-east-1.amazonaws.com") and d["regionalHostedZoneId"]
    assert d["domainNameStatus"] == "AVAILABLE"
    edge = gw.create_domain_name(domainName="edge.example.com", certificateArn=CERT)
    assert edge["distributionDomainName"].endswith(".cloudfront.net")
    with pytest.raises(ClientError) as e:
        gw.create_domain_name(domainName="edge.example.com", certificateArn=CERT)
    assert code(e) == "ConflictException"
    gw.update_domain_name(domainName="rest.example.com", patchOperations=[
        {"op": "replace", "path": "/securityPolicy", "value": "TLS_1_0"}])
    assert gw.get_domain_name(domainName="rest.example.com")["securityPolicy"] == "TLS_1_0"
    assert len(gw.get_domain_names()["items"]) == 2
    arn = "arn:aws:apigateway:us-east-1::/domainnames/rest.example.com"
    gw.tag_resource(resourceArn=arn, tags={"b": "2"})
    assert gw.get_tags(resourceArn=arn)["tags"] == {"a": "1", "b": "2"}

    with pytest.raises(ClientError) as e:
        gw.create_base_path_mapping(domainName="rest.example.com", restApiId=api, stage="nope")
    assert code(e) == "BadRequestException"
    m = gw.create_base_path_mapping(domainName="rest.example.com", restApiId=api, stage="prod")
    assert m["basePath"] == "(none)"
    gw.create_base_path_mapping(domainName="rest.example.com", basePath="v1", restApiId=api)
    assert {m["basePath"] for m in gw.get_base_path_mappings(domainName="rest.example.com")["items"]} == {"(none)", "v1"}
    assert gw.get_base_path_mapping(domainName="rest.example.com", basePath="(none)")["stage"] == "prod"
    gw.update_base_path_mapping(domainName="rest.example.com", basePath="v1", patchOperations=[
        {"op": "replace", "path": "/basePath", "value": "v2"}])
    with pytest.raises(ClientError) as e:
        gw.delete_rest_api(restApiId=api)
    assert "base path mappings" in message(e)
    gw.delete_base_path_mapping(domainName="rest.example.com", basePath="v2")
    gw.delete_base_path_mapping(domainName="rest.example.com", basePath="(none)")
    gw.delete_domain_name(domainName="rest.example.com")
    gw.delete_rest_api(restApiId=api)

    nlb = "arn:aws:elasticloadbalancing:us-east-1:000000000000:loadbalancer/net/n/1"
    link = gw.create_vpc_link(name="l", targetArns=[nlb])
    assert gw.get_vpc_link(vpcLinkId=link["id"])["status"] == "AVAILABLE"
    gw.update_vpc_link(vpcLinkId=link["id"], patchOperations=[{"op": "replace", "path": "/name", "value": "m"}])
    assert [v["name"] for v in gw.get_vpc_links()["items"]] == ["m"]
    gw.delete_vpc_link(vpcLinkId=link["id"])
    with pytest.raises(ClientError) as e:
        gw.get_vpc_link(vpcLinkId=link["id"])
    assert code(e) == "NotFoundException"


def test_request_validation(mcle):
    gw = client(mcle, "apigateway")
    api, rid = mock_api(gw)
    assert {"Empty", "Error"} <= {m["name"] for m in gw.get_models(restApiId=api)["items"]}
    schema = {"type": "object", "required": ["name"], "properties": {"name": {"type": "string", "minLength": 2}},
              "additionalProperties": False}
    gw.create_model(restApiId=api, name="Thing", contentType="application/json", schema=json.dumps(schema))
    v = gw.create_request_validator(restApiId=api, name="all", validateRequestBody=True,
                                    validateRequestParameters=True)["id"]
    assert gw.get_request_validator(restApiId=api, requestValidatorId=v)["validateRequestBody"]
    assert len(gw.get_request_validators(restApiId=api)["items"]) == 1
    gw.update_method(restApiId=api, resourceId=rid, httpMethod="POST", patchOperations=[
        {"op": "replace", "path": "/requestValidatorId", "value": v},
        {"op": "add", "path": "/requestModels/application~1json", "value": "Thing"},
        {"op": "add", "path": "/requestParameters/method.request.querystring.q", "value": "true"}])
    with pytest.raises(ClientError) as e:
        gw.delete_model(restApiId=api, modelName="Thing")
    assert code(e) == "ConflictException"
    gw.create_deployment(restApiId=api, stageName="prod")

    def post(query="?q=1", body='{"name": "ab"}'):
        return requests.post(f"{mcle}/prod/things{query}", data=body,
                             headers={"Host": f"{api}.execute-api.localhost", "Content-Type": "application/json"})

    assert post().status_code == 200
    r = post(query="")
    assert r.status_code == 400 and r.json()["message"] == "Missing required request parameters: [q]"
    for bad in ('{"name": "a"}', '{"name": "ab", "x": 1}', "[]", "not json"):
        r = post(body=bad)
        assert r.status_code == 400 and r.json()["message"] == "Invalid request body", bad

    gw.update_model(restApiId=api, modelName="Thing", patchOperations=[
        {"op": "replace", "path": "/schema", "value": json.dumps({"oneOf": [{"type": "object"}]})}])
    assert post(body='{"name": "a"}').status_code == 400  # the deployment keeps what it was made with
    with pytest.raises(ClientError) as e:
        gw.create_deployment(restApiId=api, stageName="prod")
    assert "oneOf" in message(e)
    assert gw.get_model(restApiId=api, modelName="Thing")["name"] == "Thing"
    gw.update_request_validator(restApiId=api, requestValidatorId=v, patchOperations=[
        {"op": "replace", "path": "/validateRequestBody", "value": "false"}])
    gw.create_deployment(restApiId=api, stageName="prod")
    assert post(body="not json").status_code == 200
    gw.delete_request_validator(restApiId=api, requestValidatorId=v)


def test_http_domains_mappings_and_links(mcle):
    gw = client(mcle, "apigatewayv2")
    api = gw.create_api(Name="h", ProtocolType="HTTP")["ApiId"]
    gw.create_stage(ApiId=api, StageName="$default", AutoDeploy=True)
    config = [{"CertificateArn": CERT, "EndpointType": "REGIONAL", "SecurityPolicy": "TLS_1_2"}]
    d = gw.create_domain_name(DomainName="http.example.com", DomainNameConfigurations=config, Tags={"a": "1"})
    assert d["DomainNameConfigurations"][0]["ApiGatewayDomainName"]
    assert d["DomainNameConfigurations"][0]["HostedZoneId"]
    assert gw.get_domain_name(DomainName="http.example.com")["Tags"] == {"a": "1"}
    assert [i["DomainName"] for i in gw.get_domain_names()["Items"]].count("http.example.com") == 1
    gw.update_domain_name(DomainName="http.example.com", DomainNameConfigurations=config)
    with pytest.raises(ClientError) as e:
        gw.create_api_mapping(DomainName="http.example.com", ApiId=api, Stage="nope")
    assert code(e) == "NotFoundException"
    m = gw.create_api_mapping(DomainName="http.example.com", ApiId=api, Stage="$default")
    assert m["ApiMappingKey"] == ""
    gw.update_api_mapping(DomainName="http.example.com", ApiMappingId=m["ApiMappingId"], ApiId=api,
                          ApiMappingKey="v1")
    assert gw.get_api_mapping(DomainName="http.example.com", ApiMappingId=m["ApiMappingId"])["ApiMappingKey"] == "v1"
    assert len(gw.get_api_mappings(DomainName="http.example.com")["Items"]) == 1
    gw.delete_api_mapping(DomainName="http.example.com", ApiMappingId=m["ApiMappingId"])
    gw.delete_domain_name(DomainName="http.example.com")

    link = gw.create_vpc_link(Name="l", SubnetIds=["subnet-1"], Tags={"a": "1"})
    assert link["VpcLinkStatus"] == "AVAILABLE"
    gw.update_vpc_link(VpcLinkId=link["VpcLinkId"], Name="m")
    assert gw.get_vpc_link(VpcLinkId=link["VpcLinkId"])["Name"] == "m"
    assert len(gw.get_vpc_links()["Items"]) == 1
    gw.delete_vpc_link(VpcLinkId=link["VpcLinkId"])


@pytest.fixture(scope="module")
def enforcing():
    yield from start({"MCLE_IAM": "enforce"})


def test_iam_enforce(enforcing):
    iam = client(enforcing, "iam")
    iam.create_user(UserName="dns")
    key = iam.create_access_key(UserName="dns")["AccessKey"]
    iam.put_user_policy(UserName="dns", PolicyName="p", PolicyDocument=json.dumps({
        "Version": "2012-10-17", "Statement": [{"Effect": "Allow", "Action": ["apigateway:POST", "apigateway:GET"],
                                                 "Resource": "arn:aws:apigateway:us-east-1::/domainnames*"}]}))
    gw = client(enforcing, "apigateway", key["AccessKeyId"], key["SecretAccessKey"])
    gw.create_domain_name(domainName="ok.example.com", certificateArn=CERT)
    gw.get_domain_name(domainName="ok.example.com")
    for refused in (lambda: gw.delete_domain_name(domainName="ok.example.com"),
                    lambda: gw.create_vpc_link(name="l", targetArns=["arn:x"])):
        with pytest.raises(ClientError) as e:
            refused()
        assert code(e) == "AccessDeniedException"
