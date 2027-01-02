# verifies(L2): aws/appsync: CreateGraphqlApi, GetGraphqlApi, ListGraphqlApis, UpdateGraphqlApi, DeleteGraphqlApi
# verifies(L2): aws/appsync: GetGraphqlApiEnvironmentVariables, PutGraphqlApiEnvironmentVariables
# verifies(L2): aws/appsync: TagResource, UntagResource, ListTagsForResource
# verifies(L2): aws/appsync: StartSchemaCreation, GetSchemaCreationStatus, GetIntrospectionSchema
# verifies(L2): aws/appsync: CreateType, GetType, ListTypes, UpdateType, DeleteType
# verifies(L2): aws/appsync: CreateApiKey, ListApiKeys, UpdateApiKey, DeleteApiKey
# verifies(L2): aws/appsync: CreateDataSource, GetDataSource, ListDataSources, UpdateDataSource, DeleteDataSource
# verifies(L2): aws/appsync: CreateFunction, GetFunction, ListFunctions, UpdateFunction, DeleteFunction
# verifies(L2): aws/appsync: CreateResolver, GetResolver, ListResolvers, ListResolversByFunction, UpdateResolver, DeleteResolver
# verifies(L2): aws/appsync: EvaluateCode
# verifies(L2): aws/appsyncdata: GraphqlRequest, GraphqlPreflight, AuthorizeField
import io
import json
import shutil
import time
import urllib.error
import urllib.request
import zipfile

import boto3
import pytest
from botocore.auth import SigV4Auth
from botocore.awsrequest import AWSRequest
from botocore.credentials import Credentials
from botocore.exceptions import ClientError

from conftest import start
from test_aws_cloudformation import client, code

needs_node = pytest.mark.skipif(not shutil.which("node"), reason="APPSYNC_JS runs in Node.js")

SCHEMA = """
type Note { id: ID! text: String! n: Int secret: String @aws_iam }
type NoteList { items: [Note!]! nextToken: String }
type Query {
  note(id: ID!): Note
  notes(limit: Int, nextToken: String): NoteList!
  echo(value: String!): String
  shout(value: String!): String
  direct(value: String): AWSJSON
  open: String @aws_api_key @aws_iam @aws_lambda @aws_cognito_user_pools
}
type Mutation {
  addNote(id: ID!, text: String!): Note!
  bumpNote(id: ID!, by: Int!): Note
  removeNote(id: ID!): Note
}
"""

HEADER = "import { util } from '@aws-appsync/utils';\nimport * as ddb from '@aws-appsync/utils/dynamodb';\n"
RESULT = """export function response(ctx) {
  if (ctx.error) { util.error(ctx.error.message, ctx.error.type); }
  return ctx.result;
}
"""


def js(body, response=RESULT):
    return HEADER + "export function request(ctx) {\n" + body + "\n}\n" + response


RUNTIME = {"name": "APPSYNC_JS", "runtimeVersion": "1.0.0"}
RESOLVERS = {
    ("Query", "note"): js("return ddb.get({ key: { id: ctx.args.id } });"),
    ("Query", "notes"): js("return ddb.scan({ limit: ctx.args.limit ?? 10, nextToken: ctx.args.nextToken });"),
    ("Mutation", "addNote"): js(
        "return ddb.put({ key: { id: ctx.args.id }, item: { text: ctx.args.text, n: 0 },"
        " condition: { id: { attributeExists: false } } });"),
    ("Mutation", "bumpNote"): js(
        "return ddb.update({ key: { id: ctx.args.id }, update: { n: ddb.operations.increment(ctx.args.by) } });"),
    ("Mutation", "removeNote"): js("return ddb.remove({ key: { id: ctx.args.id } });"),
}


def role(url, key, name):
    iam = client(url, "iam", key)
    arn = iam.create_role(RoleName=name, AssumeRolePolicyDocument=json.dumps({
        "Version": "2012-10-17", "Statement": [{"Effect": "Allow", "Action": "sts:AssumeRole",
                                                "Principal": {"Service": "appsync.amazonaws.com"}}]}))["Role"]["Arn"]
    iam.put_role_policy(RoleName=name, PolicyName="all", PolicyDocument=json.dumps({
        "Version": "2012-10-17", "Statement": [{"Effect": "Allow", "Action": ["dynamodb:*", "lambda:*"],
                                                "Resource": "*"}]}))
    return arn


def function(url, key, name, source, role_arn):
    zipped = io.BytesIO()
    with zipfile.ZipFile(zipped, "w") as z:
        z.writestr("index.js", source)
    lam = client(url, "lambda", key)
    return lam.create_function(FunctionName=name, Runtime="nodejs22.x", Handler="index.handler", Role=role_arn,
                               Code={"ZipFile": zipped.getvalue()})["FunctionArn"]


def post(url, api_id, body, headers=None, sandbox=None, method="POST"):
    data = body if isinstance(body, bytes) else json.dumps(body).encode()
    send = {"content-type": "application/json", **(headers or {})}
    if sandbox:
        send["x-mcle-sandbox"] = sandbox
    req = urllib.request.Request(f"{url}/_aws-graphql/{api_id}/graphql", data=data, headers=send, method=method)
    try:
        with urllib.request.urlopen(req, timeout=60) as r:
            return r.status, json.load(r)
    except urllib.error.HTTPError as e:
        return e.code, json.load(e)


def signed(url, api_id, body, access_key, secret="test"):
    data = json.dumps(body)
    request = AWSRequest(method="POST", url=f"{url}/_aws-graphql/{api_id}/graphql", data=data,
                         headers={"content-type": "application/json"})
    SigV4Auth(Credentials(access_key, secret), "appsync", "us-east-1").add_auth(request)
    return post(url, api_id, body, headers=dict(request.headers.items()))


def schema_ready(sync, api_id):
    status = sync.get_schema_creation_status(apiId=api_id)
    assert status["status"] == "SUCCESS", status


def test_control_plane(sandbox):
    url, sb = sandbox
    sync = client(url, "appsync", sb["access_key"])
    api = sync.create_graphql_api(name="a", authenticationType="API_KEY", tags={"x": "1"})["graphqlApi"]
    api_id, arn = api["apiId"], api["arn"]
    assert arn.endswith(f":apis/{api_id}") and api["uris"]["GRAPHQL"].endswith("/graphql")
    assert sync.get_graphql_api(apiId=api_id)["graphqlApi"]["name"] == "a"
    renamed = sync.update_graphql_api(apiId=api_id, name="b", authenticationType="AWS_IAM")["graphqlApi"]
    assert renamed["name"] == "b" and renamed["tags"] == {"x": "1"}
    assert [a["apiId"] for a in sync.list_graphql_apis()["graphqlApis"]] == [api_id]
    sync.tag_resource(resourceArn=arn, tags={"y": "2"})
    sync.untag_resource(resourceArn=arn, tagKeys=["x"])
    assert sync.list_tags_for_resource(resourceArn=arn)["tags"] == {"y": "2"}
    sync.put_graphql_api_environment_variables(apiId=api_id, environmentVariables={"TABLE": "t"})
    assert sync.get_graphql_api_environment_variables(apiId=api_id)["environmentVariables"] == {"TABLE": "t"}
    for args in [{"authenticationType": "OPENID_CONNECT"}, {"authenticationType": "API_KEY", "xrayEnabled": True}]:
        with pytest.raises(ClientError) as e:
            sync.create_graphql_api(name="no", **args)
        assert code(e) == "BadRequestException"

    assert sync.start_schema_creation(apiId=api_id, definition=b"type Query { a: Missing }")["status"]
    status = sync.get_schema_creation_status(apiId=api_id)
    assert status["status"] == "FAILED" and "Missing" in status["details"]
    sync.start_schema_creation(apiId=api_id, definition=SCHEMA.encode())
    schema_ready(sync, api_id)
    sdl = sync.get_introspection_schema(apiId=api_id, format="SDL")["schema"].read().decode()
    assert sdl == SCHEMA
    doc = json.loads(sync.get_introspection_schema(apiId=api_id, format="JSON")["schema"].read())
    assert doc["__schema"]["queryType"]["name"] == "Query"

    made = sync.create_type(apiId=api_id, definition="type Extra { a: Int }\n", format="SDL")["type"]
    assert made["name"] == "Extra" and made["arn"] == f"{arn}/types/Extra"
    assert sync.get_type(apiId=api_id, typeName="Extra", format="SDL")["type"]["definition"] == "type Extra { a: Int }\n"
    sync.update_type(apiId=api_id, typeName="Extra", definition="type Extra { b: String }", format="SDL")
    shape = json.loads(sync.get_type(apiId=api_id, typeName="Extra", format="JSON")["type"]["definition"])
    assert [f["name"] for f in shape["fields"]] == ["b"]
    assert "Extra" in [t["name"] for t in sync.list_types(apiId=api_id, format="SDL")["types"]]
    sync.delete_type(apiId=api_id, typeName="Extra")
    with pytest.raises(ClientError) as e:
        sync.get_type(apiId=api_id, typeName="Extra", format="SDL")
    assert code(e) == "NotFoundException"

    key = sync.create_api_key(apiId=api_id, description="k")["apiKey"]
    assert key["id"].startswith("da2-") and key["expires"] % 3600 == 0 and key["deletes"] > key["expires"]
    sync.update_api_key(apiId=api_id, id=key["id"], description="k2", expires=int(time.time()) + 30 * 86400)
    assert sync.list_api_keys(apiId=api_id)["apiKeys"][0]["description"] == "k2"
    with pytest.raises(ClientError) as e:
        sync.create_api_key(apiId=api_id, expires=int(time.time()) + 900 * 86400)
    assert code(e) == "ApiKeyValidityOutOfBoundsException"
    sync.delete_api_key(apiId=api_id, id=key["id"])

    sync.create_data_source(apiId=api_id, name="none", type="NONE")
    sync.update_data_source(apiId=api_id, name="none", type="NONE", description="d")
    assert sync.get_data_source(apiId=api_id, name="none")["dataSource"]["description"] == "d"
    assert len(sync.list_data_sources(apiId=api_id)["dataSources"]) == 1
    with pytest.raises(ClientError) as e:
        sync.create_data_source(apiId=api_id, name="web", type="HTTP", httpConfig={"endpoint": "http://x"})
    assert code(e) == "BadRequestException"

    plain = "export function request(ctx) { return {}; }\nexport function response(ctx) { return 'x'; }"
    fn = sync.create_function(apiId=api_id, name="f", dataSourceName="none", runtime=RUNTIME,
                              code=plain)["functionConfiguration"]
    fid = fn["functionId"]
    assert sync.get_function(apiId=api_id, functionId=fid)["functionConfiguration"]["name"] == "f"
    sync.update_function(apiId=api_id, functionId=fid, name="g", dataSourceName="none", runtime=RUNTIME, code=plain)
    assert [f["name"] for f in sync.list_functions(apiId=api_id)["functions"]] == ["g"]
    sync.create_resolver(apiId=api_id, typeName="Query", fieldName="echo", kind="PIPELINE", runtime=RUNTIME,
                         code=plain, pipelineConfig={"functions": [fid]})
    assert [r["fieldName"] for r in sync.list_resolvers_by_function(apiId=api_id, functionId=fid)["resolvers"]] == ["echo"]
    with pytest.raises(ClientError) as e:
        sync.delete_function(apiId=api_id, functionId=fid)
    assert code(e) == "BadRequestException"
    with pytest.raises(ClientError) as e:
        sync.create_resolver(apiId=api_id, typeName="Query", fieldName="echo", dataSourceName="none",
                             runtime=RUNTIME, code=plain)
    assert code(e) == "BadRequestException"
    with pytest.raises(ClientError) as e:
        sync.create_resolver(apiId=api_id, typeName="Query", fieldName="shout", dataSourceName="none",
                             requestMappingTemplate="{}", responseMappingTemplate="$ctx.result")
    assert code(e) == "BadRequestException" and "VTL" in str(e.value)
    sync.update_resolver(apiId=api_id, typeName="Query", fieldName="echo", dataSourceName="none",
                         runtime=RUNTIME, code=plain)
    assert sync.get_resolver(apiId=api_id, typeName="Query", fieldName="echo")["resolver"]["kind"] == "UNIT"
    assert len(sync.list_resolvers(apiId=api_id, typeName="Query")["resolvers"]) == 1
    sync.delete_resolver(apiId=api_id, typeName="Query", fieldName="echo")
    sync.delete_function(apiId=api_id, functionId=fid)
    sync.delete_data_source(apiId=api_id, name="none")
    sync.delete_graphql_api(apiId=api_id)
    with pytest.raises(ClientError) as e:
        sync.get_graphql_api(apiId=api_id)
    assert code(e) == "NotFoundException"


@needs_node
def test_code_is_checked(sandbox):
    url, sb = sandbox
    sync = client(url, "appsync", sb["access_key"])
    api_id = sync.create_graphql_api(name="a", authenticationType="API_KEY")["graphqlApi"]["apiId"]
    sync.start_schema_creation(apiId=api_id, definition=b"type Query { a: String }")
    sync.create_data_source(apiId=api_id, name="none", type="NONE")
    for bad in ["export function request() {}", "export function request() { while (true) {} }\nexport function response() {}",
                "nonsense ("]:
        with pytest.raises(ClientError) as e:
            sync.create_resolver(apiId=api_id, typeName="Query", fieldName="a", dataSourceName="none",
                                 runtime=RUNTIME, code=bad)
        assert code(e) == "BadRequestException", bad
    out = sync.evaluate_code(runtime=RUNTIME, function="request", context=json.dumps({"arguments": {"a": 2}}),
                             code=js("console.log('hi'); ctx.stash.seen = true; return ddb.get({ key: { id: ctx.args.a } });"))
    assert json.loads(out["evaluationResult"]) == {"operation": "GetItem", "key": {"id": {"N": "2"}}}
    assert out["logs"] == ["hi"] and json.loads(out["stash"]) == {"seen": True}
    out = sync.evaluate_code(runtime=RUNTIME, function="request", context="{}", code=js("util.error('no', 'Nope');"))
    assert out["error"]["message"] == "no" and "evaluationResult" not in out


@needs_node
def test_queries_and_mutations(sandbox):
    url, sb = sandbox
    key, sid = sb["access_key"], sb["id"]
    sync = client(url, "appsync", key)
    role_arn = role(url, key, "appsync-data")
    client(url, "dynamodb", key).create_table(
        TableName="notes", KeySchema=[{"AttributeName": "id", "KeyType": "HASH"}],
        AttributeDefinitions=[{"AttributeName": "id", "AttributeType": "S"}], BillingMode="PAY_PER_REQUEST")
    echo = function(url, key, "echo", "exports.handler = async (e) => {"
                    " if (e.value === 'boom' || e.arguments?.value === 'boom') throw new Error('boom');"
                    " return e.arguments ? { got: e.arguments.value, field: e.info.fieldName } : e.value.toUpperCase(); };",
                    role_arn)
    api = sync.create_graphql_api(name="notes", authenticationType="API_KEY",
                                  additionalAuthenticationProviders=[{"authenticationType": "AWS_IAM"}])["graphqlApi"]
    api_id = api["apiId"]
    sync.start_schema_creation(apiId=api_id, definition=SCHEMA.encode())
    schema_ready(sync, api_id)
    sync.create_data_source(apiId=api_id, name="table", type="AMAZON_DYNAMODB", serviceRoleArn=role_arn,
                            dynamodbConfig={"tableName": "notes", "awsRegion": "us-east-1"})
    sync.create_data_source(apiId=api_id, name="echo", type="AWS_LAMBDA", serviceRoleArn=role_arn,
                            lambdaConfig={"lambdaFunctionArn": echo})
    sync.create_data_source(apiId=api_id, name="local", type="NONE")
    for (type_name, field), source in RESOLVERS.items():
        sync.create_resolver(apiId=api_id, typeName=type_name, fieldName=field, dataSourceName="table",
                             runtime=RUNTIME, code=source)
    sync.create_resolver(apiId=api_id, typeName="Query", fieldName="echo", dataSourceName="local", runtime=RUNTIME,
                         code=js("return { payload: ctx.args.value };"))
    sync.create_resolver(apiId=api_id, typeName="Query", fieldName="direct", dataSourceName="echo")
    # A pipeline: one function calls Lambda, the next decorates what it returned.
    invoke = sync.create_function(
        apiId=api_id, name="invoke", dataSourceName="echo", runtime=RUNTIME,
        code=js("return { operation: 'Invoke', payload: { value: ctx.prev.result } };"))["functionConfiguration"]
    decorate = sync.create_function(
        apiId=api_id, name="decorate", dataSourceName="local", runtime=RUNTIME,
        code=js("return { payload: ctx.prev.result + ctx.stash.mark };"))["functionConfiguration"]
    sync.create_resolver(
        apiId=api_id, typeName="Query", fieldName="shout", kind="PIPELINE", runtime=RUNTIME,
        pipelineConfig={"functions": [invoke["functionId"], decorate["functionId"]]},
        code=js("ctx.stash.mark = '!'; return ctx.args.value;",
                "export function response(ctx) { return ctx.prev.result; }"))
    api_key = sync.create_api_key(apiId=api_id)["apiKey"]["id"]
    auth = {"x-api-key": api_key}

    def run(query, **variables):
        status, out = post(url, api_id, {"query": query, "variables": variables}, auth, sid)
        assert status == 200, out
        return out

    add = "mutation A($id: ID!, $t: String!) { addNote(id: $id, text: $t) { id text n } }"
    assert run(add, id="1", t="one") == {"data": {"addNote": {"id": "1", "text": "one", "n": 0}}}
    run(add, id="2", t="two")
    again = run(add, id="1", t="x")
    assert again["data"] is None and again["errors"][0]["errorType"] == "DynamoDB:ConditionalCheckFailedException"
    assert run('mutation { bumpNote(id: "1", by: 5) { n text } }')["data"]["bumpNote"] == {"n": 5, "text": "one"}
    assert run('{ a: note(id: "1") { text __typename } b: note(id: "9") { text } }')["data"] == {
        "a": {"text": "one", "__typename": "Note"}, "b": None}
    first = run("{ notes(limit: 1) { items { id } nextToken } }")["data"]["notes"]
    assert len(first["items"]) == 1 and first["nextToken"]
    rest = run("query N($t: String) { notes(nextToken: $t) { items { id } nextToken } }", t=first["nextToken"])
    assert {first["items"][0]["id"], rest["data"]["notes"]["items"][0]["id"]} == {"1", "2"}
    assert run('mutation { removeNote(id: "2") { text } }')["data"]["removeNote"] == {"text": "two"}
    assert client(url, "dynamodb", key).scan(TableName="notes")["Count"] == 1

    assert run('{ echo(value: "hi") shout(value: "hi") }')["data"] == {"echo": "hi", "shout": "HI!"}
    assert json.loads(run('{ direct(value: "v") }')["data"]["direct"]) == {"got": "v", "field": "direct"}
    failed = run('{ direct(value: "boom") echo(value: "ok") }')
    assert failed["data"] == {"direct": None, "echo": "ok"}
    assert failed["errors"][0]["errorType"] == "Lambda:Unhandled" and failed["errors"][0]["path"] == ["direct"]
    intro = run('{ __type(name: "Note") { fields { name } } }')["data"]["__type"]["fields"]
    assert [f["name"] for f in intro] == ["id", "text", "n", "secret"]
    assert run("{ nope }")["errors"][0]["message"].startswith("Validation error of type FieldUndefined")

    # `secret` takes IAM only; `open` every mode; anything else only the default one.
    refused = run('{ note(id: "1") { secret } open }')
    assert refused["errors"][0]["errorType"] == "Unauthorized" and refused["data"]["note"] == {"secret": None}
    status, out = signed(url, api_id, {"query": "{ open }"}, key)
    assert status == 200 and out == {"data": {"open": None}}
    status, out = signed(url, api_id, {"query": '{ note(id: "1") { text } }'}, key)
    assert out["errors"][0]["errorType"] == "Unauthorized"

    for headers in [{}, {"x-api-key": "da2-wrong"}, {"authorization": "token"}]:
        status, out = post(url, api_id, {"query": "{ open }"}, headers, sid)
        assert status == 401 and out["errors"][0]["errorType"] == "UnauthorizedException"
    assert post(url, api_id, b"{", auth, sid)[0] == 400
    assert post(url, api_id, {}, sandbox=sid, method="OPTIONS")[0] == 200

    sync.update_graphql_api(apiId=api_id, name="notes", authenticationType="API_KEY", introspectionConfig="DISABLED",
                            queryDepthLimit=1)
    assert "disabled" in run("{ __schema { queryType { name } } }")["errors"][0]["message"]
    assert run('{ note(id: "1") { text } }')["errors"][0]["errorType"] == "QueryDepthLimitReached"


@needs_node
def test_lambda_and_cognito_authorizers(sandbox):
    url, sb = sandbox
    key, sid = sb["access_key"], sb["id"]
    sync = client(url, "appsync", key)
    role_arn = role(url, key, "authorizer")
    checker = function(url, key, "checker", "exports.handler = async (e) => ({ isAuthorized: e.authorizationToken === 'let-me-in',"
                       " resolverContext: { who: 'me' }, deniedFields: ['Query.hidden'] });", role_arn)
    idp = client(url, "cognito-idp", key)
    pool = idp.create_user_pool(PoolName="p")["UserPool"]["Id"]
    app = idp.create_user_pool_client(UserPoolId=pool, ClientName="c",
                                      ExplicitAuthFlows=["ALLOW_USER_PASSWORD_AUTH"])["UserPoolClient"]["ClientId"]
    idp.admin_create_user(UserPoolId=pool, Username="ann", MessageAction="SUPPRESS")
    idp.admin_set_user_password(UserPoolId=pool, Username="ann", Password="Passw0rd!x", Permanent=True)
    idp.create_group(UserPoolId=pool, GroupName="staff")
    idp.admin_add_user_to_group(UserPoolId=pool, Username="ann", GroupName="staff")
    token = idp.initiate_auth(AuthFlow="USER_PASSWORD_AUTH", ClientId=app,
                              AuthParameters={"USERNAME": "ann", "PASSWORD": "Passw0rd!x"}
                              )["AuthenticationResult"]["IdToken"]

    api_id = sync.create_graphql_api(
        name="a", authenticationType="AMAZON_COGNITO_USER_POOLS",
        userPoolConfig={"userPoolId": pool, "awsRegion": "us-east-1", "defaultAction": "ALLOW", "appIdClientRegex": app},
        additionalAuthenticationProviders=[{"authenticationType": "AWS_LAMBDA",
                                            "lambdaAuthorizerConfig": {"authorizerUri": checker}}])["graphqlApi"]["apiId"]
    sync.start_schema_creation(apiId=api_id, definition=b"""
        type Query {
          me: AWSJSON
          staff: String @aws_cognito_user_pools(cognito_groups: ["staff"])
          admins: String @aws_cognito_user_pools(cognito_groups: ["admin"])
          hidden: String @aws_lambda
          who: AWSJSON @aws_lambda
        }""")
    sync.create_data_source(apiId=api_id, name="local", type="NONE")
    for field in ["me", "who"]:
        sync.create_resolver(apiId=api_id, typeName="Query", fieldName=field, dataSourceName="local",
                             runtime=RUNTIME, code=js("return { payload: ctx.identity };"))

    status, out = post(url, api_id, {"query": "{ me staff admins }"}, {"authorization": token}, sid)
    assert status == 200, out
    identity = json.loads(out["data"]["me"])
    assert identity["username"] == "ann" and identity["groups"] == ["staff"]
    assert [e["path"] for e in out["errors"]] == [["admins"]]

    status, out = post(url, api_id, {"query": "{ who hidden }"}, {"authorization": "let-me-in"}, sid)
    assert status == 200, out
    assert json.loads(out["data"]["who"]) == {"resolverContext": {"who": "me"}}
    assert [e["errorType"] for e in out["errors"]] == ["Unauthorized"]
    assert post(url, api_id, {"query": "{ who }"}, {"authorization": "nope"}, sid)[0] == 401
    assert post(url, api_id, {"query": "{ who }"}, {"authorization": token + "x"}, sid)[0] == 401


@pytest.fixture(scope="module")
def enforcing():
    yield from start({"MCLE_IAM": "enforce"})


@needs_node
def test_iam_authorization_is_per_field(enforcing):
    sync = client(enforcing, "appsync")
    api = sync.create_graphql_api(name="a", authenticationType="AWS_IAM")["graphqlApi"]
    api_id = api["apiId"]
    sync.start_schema_creation(apiId=api_id, definition=b"type Query { yes: String no: String }")
    iam = client(enforcing, "iam")
    iam.create_user(UserName="u")
    creds = iam.create_access_key(UserName="u")["AccessKey"]
    iam.put_user_policy(UserName="u", PolicyName="p", PolicyDocument=json.dumps({
        "Version": "2012-10-17", "Statement": [{"Effect": "Allow", "Action": "appsync:GraphQL",
                                                "Resource": f"{api['arn']}/types/Query/fields/yes"}]}))
    status, out = signed(enforcing, api_id, {"query": "{ yes no }"}, creds["AccessKeyId"], creds["SecretAccessKey"])
    assert status == 200 and [e["path"] for e in out["errors"]] == [["no"]], out
