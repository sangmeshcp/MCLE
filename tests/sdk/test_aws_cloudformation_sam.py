# verifies(L2): aws/cloudformation: CreateStack, UpdateStack, CreateChangeSet, ExecuteChangeSet, GetTemplate, GetTemplateSummary
# The AWS::Serverless-2016-10-31 transform.
import io
import json
import shutil
import time
import zipfile

import pytest
import requests
from botocore.exceptions import ClientError

from conftest import start
from test_aws_cloudformation import WAIT, client, code, message

QUICK = {"WaiterConfig": WAIT}
CAPS = ["CAPABILITY_IAM", "CAPABILITY_AUTO_EXPAND"]

HANDLER = """
import json, os, boto3

def handler(event, context):
    table = os.environ.get('TABLE')
    if table and event.get('Records'):
        ids = [r.get('messageId') or r.get('s3', {}).get('object', {}).get('key')
               or r.get('Sns', {}).get('Message') or r.get('eventID') for r in event['Records']]
        for i in ids:
            boto3.client('dynamodb').put_item(TableName=table, Item={'id': {'S': str(i)}})
    return {'statusCode': 200, 'body': json.dumps({'path': event.get('path') or event.get('rawPath'),
                                                   'stage': os.environ.get('STAGE')})}
"""

TEMPLATE = {
    "AWSTemplateFormatVersion": "2010-09-09",
    "Transform": "AWS::Serverless-2016-10-31",
    "Globals": {"Function": {"Runtime": "python3.12", "Handler": "index.handler", "Timeout": 20,
                             "Environment": {"Variables": {"STAGE": "test"}}}},
    "Resources": {
        "Seen": {"Type": "AWS::Serverless::SimpleTable"},
        "Jobs": {"Type": "AWS::SQS::Queue"},
        "News": {"Type": "AWS::SNS::Topic"},
        "Uploads": {"Type": "AWS::S3::Bucket"},
        "Hello": {"Type": "AWS::Serverless::Function", "Properties": {
            "InlineCode": HANDLER,
            "AutoPublishAlias": "live",
            "Environment": {"Variables": {"TABLE": {"Ref": "Seen"}}},
            "Policies": [{"DynamoDBCrudPolicy": {"TableName": {"Ref": "Seen"}}}],
            "Events": {
                "Get": {"Type": "Api", "Properties": {"Path": "/hello/{name}", "Method": "get"}},
                "Http": {"Type": "HttpApi", "Properties": {"Path": "/hi", "Method": "GET"}},
                "Work": {"Type": "SQS", "Properties": {"Queue": {"Fn::GetAtt": ["Jobs", "Arn"]}, "BatchSize": 1}},
                "Note": {"Type": "SNS", "Properties": {"Topic": {"Ref": "News"}}},
                "Upload": {"Type": "S3", "Properties": {"Bucket": {"Ref": "Uploads"}, "Events": "s3:ObjectCreated:*"}},
                "Tick": {"Type": "Schedule", "Properties": {"Schedule": "rate(1 hour)"}},
                "Order": {"Type": "EventBridgeRule", "Properties": {"Pattern": {"source": ["shop"]}}},
            }}},
        "Flow": {"Type": "AWS::Serverless::StateMachine", "Properties": {
            "Definition": {"StartAt": "Done", "States": {"Done": {"Type": "Pass", "End": True}}},
            "Policies": [{"LambdaInvokePolicy": {"FunctionName": {"Ref": "Hello"}}}]}},
    },
    "Outputs": {
        "Rest": {"Value": {"Ref": "ServerlessRestApi"}},
        "Http": {"Value": {"Ref": "ServerlessHttpApi"}},
        "Alias": {"Value": {"Ref": "Hello.Alias"}},
        "Flow": {"Value": {"Ref": "Flow"}},
    },
}


def until(check, seconds=30):
    deadline = time.time() + seconds
    while True:
        value = check()
        if value or time.time() > deadline:
            return value
        time.sleep(0.3)


def invoke(url, api, path):
    return requests.get(f"{url}{path}", headers={"Host": f"{api}.execute-api.localhost"}, timeout=30)


def outputs(cfn, name):
    return {o["OutputKey"]: o["OutputValue"] for o in cfn.describe_stacks(StackName=name)["Stacks"][0]["Outputs"]}


def why(cfn, name):
    return [e.get("ResourceStatusReason") for e in cfn.describe_stack_events(StackName=name)["StackEvents"]
            if "FAILED" in e["ResourceStatus"]]


def deploy(url, name, key="test", secret="test"):
    cfn = client(url, "cloudformation", key, secret)
    with pytest.raises(ClientError) as e:
        cfn.create_stack(StackName=name, TemplateBody=json.dumps(TEMPLATE), Capabilities=["CAPABILITY_IAM"])
    assert code(e) == "InsufficientCapabilitiesException" and "CAPABILITY_AUTO_EXPAND" in message(e)
    cfn.create_stack(StackName=name, TemplateBody=json.dumps(TEMPLATE), Capabilities=CAPS)
    try:
        cfn.get_waiter("stack_create_complete").wait(StackName=name, **QUICK)
    except Exception:
        raise AssertionError(why(cfn, name))
    return cfn


def test_sam_application(mcle):
    cfn = deploy(mcle, "samapp")
    resources = {r["LogicalResourceId"]: r["ResourceType"]
                 for r in cfn.list_stack_resources(StackName="samapp")["StackResourceSummaries"]}
    for logical, kind in {
        "Hello": "AWS::Lambda::Function", "HelloRole": "AWS::IAM::Role",
        "HelloAliaslive": "AWS::Lambda::Alias", "HelloWork": "AWS::Lambda::EventSourceMapping",
        "HelloNote": "AWS::SNS::Subscription", "HelloNotePermission": "AWS::Lambda::Permission",
        "HelloUploadPermission": "AWS::Lambda::Permission", "HelloTick": "AWS::Events::Rule",
        "HelloTickPermission": "AWS::Lambda::Permission", "HelloOrder": "AWS::Events::Rule",
        "HelloGetPermissionProd": "AWS::Lambda::Permission", "HelloHttpPermission": "AWS::Lambda::Permission",
        "ServerlessRestApi": "AWS::ApiGateway::RestApi", "ServerlessRestApiProdStage": "AWS::ApiGateway::Stage",
        "ServerlessHttpApi": "AWS::ApiGatewayV2::Api",
        "ServerlessHttpApiApiGatewayDefaultStage": "AWS::ApiGatewayV2::Stage",
        "Seen": "AWS::DynamoDB::Table", "Flow": "AWS::StepFunctions::StateMachine",
        "FlowRole": "AWS::IAM::Role",
    }.items():
        assert resources.get(logical) == kind, logical
    assert any(r.startswith("HelloVersion") for r in resources)
    assert any(r.startswith("ServerlessRestApiDeployment") for r in resources)

    out = outputs(cfn, "samapp")
    assert out["Alias"].endswith(":live")
    r = invoke(mcle, out["Rest"], "/Prod/hello/ann")
    assert r.status_code == 200 and r.json() == {"path": "/hello/ann", "stage": "test"}, r.text
    r = invoke(mcle, out["Http"], "/hi")
    assert r.status_code == 200 and r.json()["path"] == "/hi", r.text

    original = cfn.get_template(StackName="samapp", TemplateStage="Original")["TemplateBody"]
    assert "AWS::Serverless::Function" in json.dumps(original)
    processed = cfn.get_template(StackName="samapp", TemplateStage="Processed")["TemplateBody"]
    assert "AWS::Serverless::Function" not in json.dumps(processed)

    physical = {r["LogicalResourceId"]: r["PhysicalResourceId"]
                for r in cfn.list_stack_resources(StackName="samapp")["StackResourceSummaries"]}
    seen = client(mcle, "dynamodb")
    sent = client(mcle, "sqs").send_message(QueueUrl=physical["Jobs"], MessageBody="job")["MessageId"]
    client(mcle, "sns").publish(TopicArn=physical["News"], Message="note")
    client(mcle, "s3").put_object(Bucket=physical["Uploads"], Key="photo", Body=b"x")

    def arrived():
        ids = {i["id"]["S"] for i in seen.scan(TableName=physical["Seen"])["Items"]}
        return {sent, "note", "photo"} <= ids
    assert until(arrived)

    # A change set needs no CAPABILITY_AUTO_EXPAND, and an update publishes a new version.
    changed = json.loads(json.dumps(TEMPLATE))
    changed["Resources"]["Hello"]["Properties"]["InlineCode"] = HANDLER.replace("'stage'", "'env'")
    cfn.create_change_set(StackName="samapp", ChangeSetName="two", TemplateBody=json.dumps(changed),
                          Capabilities=["CAPABILITY_IAM"])
    cfn.get_waiter("change_set_create_complete").wait(StackName="samapp", ChangeSetName="two", **QUICK)
    cfn.execute_change_set(StackName="samapp", ChangeSetName="two")
    cfn.get_waiter("stack_update_complete").wait(StackName="samapp", **QUICK)
    lam = client(mcle, "lambda")
    assert lam.get_alias(FunctionName=physical["Hello"], Name="live")["FunctionVersion"] == "2"
    assert invoke(mcle, out["Rest"], "/Prod/hello/ann").json()["env"] == "test"

    client(mcle, "s3").delete_object(Bucket=physical["Uploads"], Key="photo")
    cfn.delete_stack(StackName="samapp")
    try:
        cfn.get_waiter("stack_delete_complete").wait(StackName="samapp", **QUICK)
    except Exception:
        raise AssertionError(why(cfn, "samapp"))


def test_sam_rejects_what_it_does_not_support(mcle):
    cfn = client(mcle, "cloudformation")

    def refused(resource, text):
        body = {"Transform": "AWS::Serverless-2016-10-31", "Resources": {"F": resource}}
        with pytest.raises(ClientError) as e:
            cfn.create_stack(StackName="nope", TemplateBody=json.dumps(body), Capabilities=CAPS)
        assert code(e) == "ValidationError" and text in message(e), message(e)

    function = {"Handler": "index.handler", "Runtime": "python3.12", "InlineCode": "x"}
    refused({"Type": "AWS::Serverless::Function",
             "Properties": {**function, "DeploymentPreference": {"Type": "AllAtOnce"}}}, "DeploymentPreference")
    refused({"Type": "AWS::Serverless::Function",
             "Properties": {**function, "Policies": [{"MadeUpPolicy": {}}]}}, "MadeUpPolicy")
    refused({"Type": "AWS::Serverless::Function",
             "Properties": {"Handler": "a.b", "Runtime": "python3.12", "CodeUri": "./src"}}, "CodeUri")
    refused({"Type": "AWS::Serverless::LayerVersion", "Properties": {}}, "ContentUri")
    refused({"Type": "AWS::Serverless::GraphQLApi"}, "GraphQLApi")


@pytest.fixture(scope="module")
def enforcing():
    yield from start({"MCLE_IAM": "enforce"})


def test_sam_under_enforce(enforcing):
    iam = client(enforcing, "iam")
    iam.create_user(UserName="dev")
    key = iam.create_access_key(UserName="dev")["AccessKey"]
    keys = (key["AccessKeyId"], key["SecretAccessKey"])
    cfn = client(enforcing, "cloudformation", *keys)
    iam.put_user_policy(UserName="dev", PolicyName="p", PolicyDocument=json.dumps({
        "Version": "2012-10-17", "Statement": [{"Effect": "Allow", "Action": "cloudformation:*", "Resource": "*"}]}))
    cfn.create_stack(StackName="denied", TemplateBody=json.dumps(TEMPLATE), Capabilities=CAPS)
    until(lambda: cfn.describe_stacks(StackName="denied")["Stacks"][0]["StackStatus"] == "ROLLBACK_COMPLETE")
    assert any("not authorized" in (r or "") for r in why(cfn, "denied")), why(cfn, "denied")

    iam.put_user_policy(UserName="dev", PolicyName="p", PolicyDocument=json.dumps({
        "Version": "2012-10-17", "Statement": [{"Effect": "Allow", "Action": "*", "Resource": "*"}]}))
    cfn = deploy(enforcing, "allowed", *keys)
    out = outputs(cfn, "allowed")
    r = invoke(enforcing, out["Rest"], "/Prod/hello/ann")
    assert r.status_code == 200, r.text


def test_layer_version(sandbox):
    url, sb = sandbox
    s3 = client(url, "s3", sb["access_key"])
    cf = client(url, "cloudformation", sb["access_key"])
    s3.create_bucket(Bucket="artifacts")
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w") as z:
        z.writestr("python/helper.py", "WORD = 'layered'\n")
    s3.put_object(Bucket="artifacts", Key="layer.zip", Body=buf.getvalue())
    template = {"Transform": "AWS::Serverless-2016-10-31", "Resources": {
        "Deps": {"Type": "AWS::Serverless::LayerVersion", "Properties": {
            "ContentUri": "s3://artifacts/layer.zip", "LayerName": "deps", "RetentionPolicy": "Delete",
            "CompatibleRuntimes": ["python3.12"]}},
        "F": {"Type": "AWS::Serverless::Function", "Properties": {
            "FunctionName": "layered", "Runtime": "python3.12", "Handler": "index.handler",
            "InlineCode": "import helper\ndef handler(e, c):\n    return helper.WORD\n",
            "Layers": [{"Ref": "Deps"}]}}}}
    cf.create_stack(StackName="layers", TemplateBody=json.dumps(template), Capabilities=CAPS)
    cf.get_waiter("stack_create_complete").wait(StackName="layers", **QUICK)
    lam = client(url, "lambda", sb["access_key"])
    assert lam.get_function_configuration(FunctionName="layered")["Layers"][0]["Arn"].endswith(":layer:deps:1")
    if shutil.which("python3"):
        assert json.loads(lam.invoke(FunctionName="layered")["Payload"].read()) == "layered"
    cf.delete_stack(StackName="layers")
    cf.get_waiter("stack_delete_complete").wait(StackName="layers", **QUICK)
    assert lam.list_layers()["Layers"] == []
