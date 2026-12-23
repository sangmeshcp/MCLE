# verifies(L2): aws/cloudformation: CreateStack, UpdateStack, DeleteStack, CustomResourceResponse
import json
import time

import requests
from botocore.exceptions import ClientError
import pytest

from test_aws_cloudformation import allow, client, enforcing, message, scoped, settled, user_with  # noqa: F401

FAMILY = """
AWSTemplateFormatVersion: 2010-09-09
Parameters:
  Stage:
    Type: String
    Default: dev
Mappings:
  Sizes:
    dev: {memory: 128}
Resources:
  Role:
    Type: AWS::IAM::Role
    Properties:
      AssumeRolePolicyDocument:
        Version: '2012-10-17'
        Statement:
          - Effect: Allow
            Principal: {Service: lambda.amazonaws.com}
            Action: sts:AssumeRole
  Queue:
    Type: AWS::SQS::Queue
  Logs:
    Type: AWS::Logs::LogGroup
    Properties:
      LogGroupName: !Sub /aws/lambda/${AWS::StackName}
      RetentionInDays: 7
  Config:
    Type: AWS::SSM::Parameter
    Properties:
      Name: !Sub /${AWS::StackName}/greeting
      Type: String
      Value: hello
      Tags: {team: a}
  Password:
    Type: AWS::SecretsManager::Secret
    Properties:
      GenerateSecretString:
        SecretStringTemplate: '{"user": "admin"}'
        GenerateStringKey: password
        PasswordLength: 20
        ExcludePunctuation: true
  Function:
    Type: AWS::Lambda::Function
    Properties:
      FunctionName: !Sub ${AWS::StackName}-fn
      Runtime: python3.12
      Handler: index.handler
      Role: !GetAtt Role.Arn
      MemorySize: !FindInMap [Sizes, !Ref Stage, memory]
      Environment:
        Variables:
          GREETING: !Sub '{{resolve:ssm:/${AWS::StackName}/greeting}}'
          PARAM: !Ref Config
          USER: !Sub '{{resolve:secretsmanager:${Password}:SecretString:user}}'
      Code:
        ZipFile: |
          import os
          def handler(event, context):
              return {"greeting": os.environ["GREETING"], "user": os.environ["USER"]}
  Version:
    Type: AWS::Lambda::Version
    Properties:
      FunctionName: !Ref Function
  Live:
    Type: AWS::Lambda::Alias
    Properties:
      Name: live
      FunctionName: !Ref Function
      FunctionVersion: !GetAtt Version.Version
  Poll:
    Type: AWS::Lambda::EventSourceMapping
    Properties:
      FunctionName: !Ref Function
      EventSourceArn: !GetAtt Queue.Arn
      BatchSize: 1
  Rule:
    Type: AWS::Events::Rule
    Properties:
      ScheduleExpression: rate(5 minutes)
      State: DISABLED
      Targets:
        - Id: fn
          Arn: !GetAtt Function.Arn
  Allow:
    Type: AWS::Lambda::Permission
    Properties:
      FunctionName: !GetAtt Function.Arn
      Action: lambda:InvokeFunction
      Principal: events.amazonaws.com
      SourceArn: !GetAtt Rule.Arn
  Key:
    Type: AWS::KMS::Key
    Properties:
      EnableKeyRotation: true
      PendingWindowInDays: 7
  KeyName:
    Type: AWS::KMS::Alias
    Properties:
      AliasName: !Sub alias/${AWS::StackName}
      TargetKeyId: !Ref Key
  Repository:
    Type: AWS::ECR::Repository
    Properties:
      LifecyclePolicy:
        LifecyclePolicyText: '{"rules":[{"rulePriority":1,"selection":{"tagStatus":"untagged","countType":"imageCountMoreThan","countNumber":1},"action":{"type":"expire"}}]}'
      EmptyOnDelete: true
  Meta:
    Type: AWS::CDK::Metadata
    Properties: {Analytics: x}
Outputs:
  Secret: {Value: !Ref Password}
  Repo: {Value: !GetAtt Repository.RepositoryUri}
"""


def test_yaml_template_with_the_lambda_family(sandbox):
    url, sb = sandbox
    make = scoped(sb)
    cfn = make(url, "cloudformation")
    cfn.create_stack(StackName="fam", TemplateBody=FAMILY, Capabilities=["CAPABILITY_IAM"])
    assert settled(cfn, "fam") == "CREATE_COMPLETE", failures(cfn, "fam")
    lam = make(url, "lambda")
    reply = json.load(lam.invoke(FunctionName="fam-fn", Qualifier="live")["Payload"])
    assert reply == {"greeting": "hello", "user": "admin"}
    config = lam.get_function_configuration(FunctionName="fam-fn")
    assert config["MemorySize"] == 128 and config["Environment"]["Variables"]["PARAM"] == "/fam/greeting"
    assert lam.list_event_source_mappings(FunctionName="fam-fn")["EventSourceMappings"][0]["BatchSize"] == 1
    statements = json.loads(lam.get_policy(FunctionName="fam-fn")["Policy"])["Statement"]
    assert [s["Principal"] for s in statements] == [{"Service": "events.amazonaws.com"}]
    outputs = {o["OutputKey"]: o["OutputValue"] for o in cfn.describe_stacks(StackName="fam")["Stacks"][0]["Outputs"]}
    secret = json.loads(make(url, "secretsmanager").get_secret_value(SecretId=outputs["Secret"])["SecretString"])
    assert secret["user"] == "admin" and len(secret["password"]) == 20 and secret["password"].isalnum()
    assert make(url, "logs").describe_log_groups()["logGroups"][0]["retentionInDays"] == 7
    assert make(url, "events").list_targets_by_rule(Rule=make(url, "events").list_rules()["Rules"][0]["Name"])["Targets"]
    assert make(url, "kms").describe_key(KeyId="alias/fam")["KeyMetadata"]["Enabled"]
    assert make(url, "ecr").describe_repositories()["repositories"][0]["repositoryUri"] == outputs["Repo"]
    # The value behind a dynamic reference is not stored in the template or the events.
    assert "{{resolve:" in cfn.get_template(StackName="fam")["TemplateBody"]

    changed = FAMILY.replace("RetentionInDays: 7", "RetentionInDays: 14").replace("BatchSize: 1", "BatchSize: 5") \
        .replace('return {"greeting"', 'return {"v": 2, "greeting"').replace("Value: hello", "Value: hi") \
        .replace("rate(5 minutes)", "rate(1 hour)")
    cfn.update_stack(StackName="fam", TemplateBody=changed, Capabilities=["CAPABILITY_IAM"])
    assert settled(cfn, "fam") == "UPDATE_COMPLETE", failures(cfn, "fam")
    assert json.load(lam.invoke(FunctionName="fam-fn")["Payload"])["v"] == 2
    assert make(url, "logs").describe_log_groups()["logGroups"][0]["retentionInDays"] == 14
    assert lam.list_event_source_mappings(FunctionName="fam-fn")["EventSourceMappings"][0]["BatchSize"] == 5

    cfn.delete_stack(StackName="fam")
    deadline = time.time() + 30
    while cfn.describe_stacks()["Stacks"]:
        assert time.time() < deadline, failures(cfn, "fam")
        time.sleep(0.05)
    assert lam.list_functions()["Functions"] == []
    assert make(url, "logs").describe_log_groups()["logGroups"] == []
    assert make(url, "ssm").describe_parameters()["Parameters"] == []
    assert make(url, "secretsmanager").list_secrets()["SecretList"] == []
    assert make(url, "events").list_rules()["Rules"] == []
    assert make(url, "ecr").describe_repositories()["repositories"] == []
    assert make(url, "lambda").list_event_source_mappings()["EventSourceMappings"] == []


def failures(cfn, name):
    events = cfn.describe_stack_events(StackName=name)["StackEvents"]
    return [(e["LogicalResourceId"], e.get("ResourceStatusReason")) for e in events if "FAILED" in e["ResourceStatus"]]


HANDLER = """
import json, urllib.request
def handler(event, context):
    props = event["ResourceProperties"]
    if props.get("Crash"):
        raise RuntimeError("handler broke")
    if props.get("Silent"):
        return
    failed = props.get("Fail") == event["RequestType"]
    body = {
        "Status": "FAILED" if failed else "SUCCESS",
        "Reason": "asked to fail",
        "StackId": event["StackId"],
        "RequestId": event["RequestId"],
        "LogicalResourceId": event["LogicalResourceId"],
        "PhysicalResourceId": "thing-" + props.get("Name", "x"),
        "Data": {"Echo": props.get("Name", "x"), "Kind": event["RequestType"],
                 "Old": event.get("OldResourceProperties", {}).get("Name", "")},
    }
    urllib.request.urlopen(urllib.request.Request(event["ResponseURL"], data=json.dumps(body).encode(), method="PUT"))
"""


def custom(**props):
    return json.dumps({
        "Resources": {
            "Role": {"Type": "AWS::IAM::Role", "Properties": {"AssumeRolePolicyDocument": {
                "Version": "2012-10-17", "Statement": [{"Effect": "Allow", "Principal": {
                    "Service": "lambda.amazonaws.com"}, "Action": "sts:AssumeRole"}]}}},
            "Handler": {"Type": "AWS::Lambda::Function", "Properties": {
                "Runtime": "python3.12", "Handler": "index.handler", "Role": {"Fn::GetAtt": ["Role", "Arn"]},
                "Code": {"ZipFile": HANDLER}}},
            "Thing": {"Type": "Custom::Thing", "Properties": {
                "ServiceToken": {"Fn::GetAtt": ["Handler", "Arn"]}, **props}},
        },
        "Outputs": {
            "Echo": {"Value": {"Fn::GetAtt": ["Thing", "Echo"]}},
            "Kind": {"Value": {"Fn::GetAtt": ["Thing", "Kind"]}},
            "Old": {"Value": {"Fn::Sub": "[${Thing.Old}]"}},
            "Id": {"Value": {"Ref": "Thing"}},
        },
    })


def test_custom_resources(sandbox):
    url, sb = sandbox
    cfn = scoped(sb)(url, "cloudformation")
    deploy = {"Capabilities": ["CAPABILITY_IAM"]}

    def outputs():
        stack = cfn.describe_stacks(StackName="c")["Stacks"][0]
        return {o["OutputKey"]: o["OutputValue"] for o in stack["Outputs"]}

    cfn.create_stack(StackName="c", TemplateBody=custom(Name="one"), **deploy)
    assert settled(cfn, "c") == "CREATE_COMPLETE", failures(cfn, "c")
    assert outputs() == {"Echo": "one", "Kind": "Create", "Old": "[]", "Id": "thing-one"}
    # A new physical id replaces the resource: the old one is deleted afterwards.
    cfn.update_stack(StackName="c", TemplateBody=custom(Name="two"), **deploy)
    assert settled(cfn, "c") == "UPDATE_COMPLETE", failures(cfn, "c")
    assert outputs() == {"Echo": "two", "Kind": "Update", "Old": "[one]", "Id": "thing-two"}
    events = cfn.describe_stack_events(StackName="c")["StackEvents"]
    assert any(e["ResourceStatus"] == "DELETE_COMPLETE" and e["PhysicalResourceId"] == "thing-one" for e in events)

    cfn.update_stack(StackName="c", TemplateBody=custom(Name="two", Fail="Update"), **deploy)
    # The rollback sends the handler the old properties, which it accepts.
    assert settled(cfn, "c") == "UPDATE_ROLLBACK_COMPLETE"
    assert any("asked to fail" in str(r) for _, r in failures(cfn, "c"))
    assert outputs()["Echo"] == "two"
    cfn.delete_stack(StackName="c")
    deadline = time.time() + 30
    while cfn.describe_stacks()["Stacks"]:
        assert time.time() < deadline, failures(cfn, "c")
        time.sleep(0.05)


@pytest.mark.parametrize("props,reason", [
    ({"Fail": "Create"}, "asked to fail"),
    ({"Crash": "yes"}, "handler broke"),
    ({"Silent": "yes", "ServiceTimeout": "1"}, "did not receive a response"),
], ids=["failed", "crash", "silent"])
def test_custom_resource_failures_roll_back(sandbox, props, reason):
    url, sb = sandbox
    cfn = scoped(sb)(url, "cloudformation")
    cfn.create_stack(StackName="c", TemplateBody=custom(**props), Capabilities=["CAPABILITY_IAM"])
    status = settled(cfn, "c")
    assert any(reason in str(r) for _, r in failures(cfn, "c")), failures(cfn, "c")
    # Nothing was made, so the handler is not asked to delete.
    assert status == "ROLLBACK_COMPLETE"


def test_response_urls_are_one_time_secrets(sandbox):
    url, sb = sandbox
    for path in ("/_aws-cfn-response/64656661756c74/guess", "/_aws-cfn-response/zz/x"):
        r = requests.put(url + path, data=json.dumps({"Status": "SUCCESS"}), timeout=10)
        assert r.status_code == 403, r.text


def test_custom_service_token_must_be_local(sandbox):
    url, sb = sandbox
    cfn = scoped(sb)(url, "cloudformation")
    for token in ("https://example.com/hook", "arn:aws:lambda:us-east-1:999999999999:function:f"):
        cfn.create_stack(StackName="t" + str(len(token)), TemplateBody=json.dumps(
            {"Resources": {"T": {"Type": "Custom::T", "Properties": {"ServiceToken": token}}}}))
        assert settled(cfn, "t" + str(len(token))) == "ROLLBACK_COMPLETE"
        assert any("must be the ARN" in str(r) for _, r in failures(cfn, "t" + str(len(token))))


def test_nested_stacks(sandbox):
    url, sb = sandbox
    make = scoped(sb)
    cfn, s3, sqs = make(url, "cloudformation"), make(url, "s3"), make(url, "sqs")
    s3.create_bucket(Bucket="nest")

    def child(timeout):
        return ("Parameters:\n  Name: {Type: String}\nResources:\n  Q:\n    Type: AWS::SQS::Queue\n"
                f"    Properties: {{QueueName: !Ref Name, VisibilityTimeout: {timeout}}}\n"
                "Outputs:\n  Url: {Value: !Ref Q}\n")

    def parent(key):
        return json.dumps({"Resources": {"Child": {"Type": "AWS::CloudFormation::Stack", "Properties": {
            "TemplateURL": f"{url}/nest/{key}", "Parameters": {"Name": "nested"}}}},
            "Outputs": {"Url": {"Value": {"Fn::GetAtt": ["Child", "Outputs.Url"]}}}})

    s3.put_object(Bucket="nest", Key="a.yaml", Body=child(10))
    s3.put_object(Bucket="nest", Key="b.yaml", Body=child(20))
    cfn.create_stack(StackName="parent", TemplateBody=parent("a.yaml"))
    assert settled(cfn, "parent") == "CREATE_COMPLETE", failures(cfn, "parent")
    queue = cfn.describe_stacks(StackName="parent")["Stacks"][0]["Outputs"][0]["OutputValue"]
    assert queue.endswith("/nested") and len(cfn.describe_stacks()["Stacks"]) == 2
    cfn.update_stack(StackName="parent", TemplateBody=parent("b.yaml"))
    assert settled(cfn, "parent") == "UPDATE_COMPLETE", failures(cfn, "parent")
    got = sqs.get_queue_attributes(QueueUrl=queue, AttributeNames=["VisibilityTimeout"])
    assert got["Attributes"]["VisibilityTimeout"] == "20"
    cfn.delete_stack(StackName="parent")
    deadline = time.time() + 30
    while cfn.describe_stacks()["Stacks"]:
        assert time.time() < deadline, failures(cfn, "parent")
        time.sleep(0.05)
    assert sqs.list_queues().get("QueueUrls", []) == []

    # A template that includes itself stops at the depth limit and leaves nothing behind.
    s3.put_object(Bucket="nest", Key="self.json", Body=json.dumps({"Resources": {"Again": {
        "Type": "AWS::CloudFormation::Stack", "Properties": {"TemplateURL": f"{url}/nest/self.json"}}}}))
    cfn.create_stack(StackName="loop", TemplateURL=f"{url}/nest/self.json")
    assert settled(cfn, "loop") == "ROLLBACK_COMPLETE"


def test_yaml_is_read_as_cloudformation_does(sandbox):
    url, sb = sandbox
    cfn = scoped(sb)(url, "cloudformation")
    with pytest.raises(ClientError) as e:
        cfn.create_stack(StackName="y", TemplateBody="Resources: &r\n  Q: {Type: AWS::SQS::Queue}\nOutputs: *r\n")
    assert "aliases" in message(e)
    with pytest.raises(ClientError) as e:
        cfn.create_stack(StackName="y", TemplateBody="Resources:\n  Q:\n    Type: AWS::SQS::Queue\n    Properties: {QueueName: '{{resolve:ssm-secure:x}}'}\n")
    assert "dynamic reference" in message(e)


def test_custom_resource_under_enforce(enforcing):
    """The handler answers without credentials; invoking it takes the stack's own permission."""
    url = enforcing
    body = custom(Name="one")
    admin = client(url, "cloudformation")
    admin.create_stack(StackName="ok", TemplateBody=body, Capabilities=["CAPABILITY_IAM"])
    assert settled(admin, "ok") == "CREATE_COMPLETE", failures(admin, "ok")

    limited = user_with(url, "limited", allow("cloudformation:*", "iam:*", "lambda:CreateFunction",
                                              "lambda:GetFunction", "lambda:DeleteFunction"))
    limited.create_stack(StackName="no", TemplateBody=body, Capabilities=["CAPABILITY_IAM"])
    assert settled(limited, "no") == "ROLLBACK_COMPLETE"
    assert any("lambda:Invoke" in str(r) for _, r in failures(limited, "no")), failures(limited, "no")


def test_dynamic_references_need_the_stacks_permission(enforcing):
    url = enforcing
    client(url, "ssm").put_parameter(Name="hidden", Type="String", Value="s3cr3t")
    limited = user_with(url, "reader", allow("cloudformation:*", "sqs:*"))
    limited.create_stack(StackName="leak", TemplateBody=json.dumps({"Resources": {"Q": {
        "Type": "AWS::SQS::Queue", "Properties": {"QueueName": "{{resolve:ssm:hidden}}"}}}}))
    assert settled(limited, "leak") == "ROLLBACK_COMPLETE"
    assert any("ssm:GetParameter" in str(r) for _, r in failures(limited, "leak"))
    assert client(url, "sqs").list_queues().get("QueueUrls", []) == []


def test_custom_resource_over_sns_waits_and_survives_a_state_import(sandbox):
    url, sb = sandbox
    make = scoped(sb)
    cfn, sns, sqs = make(url, "cloudformation"), make(url, "sns"), make(url, "sqs")
    topic = sns.create_topic(Name="t")["TopicArn"]
    queue = sqs.create_queue(QueueName="q")["QueueUrl"]
    arn = sqs.get_queue_attributes(QueueUrl=queue, AttributeNames=["QueueArn"])["Attributes"]["QueueArn"]
    sns.subscribe(TopicArn=topic, Protocol="sqs", Endpoint=arn, Attributes={"RawMessageDelivery": "true"})
    cfn.create_stack(StackName="s", TemplateBody=json.dumps({"Resources": {"T": {
        "Type": "AWS::CloudFormation::CustomResource", "Properties": {"ServiceToken": topic, "Name": "n"}}}}))
    deadline = time.time() + 20
    while not (got := sqs.receive_message(QueueUrl=queue, WaitTimeSeconds=1).get("Messages")):
        assert time.time() < deadline
    event = json.loads(got[0]["Body"])
    assert event["ResourceProperties"]["Name"] == "n" and event["RequestType"] == "Create"

    header = {"X-Mcle-Sandbox": sb["id"]}
    state = requests.get(url + "/_mcle/state/export", headers=header, timeout=10)
    state.raise_for_status()
    requests.post(url + "/_mcle/state/import", headers=header, data=state.content, timeout=10).raise_for_status()
    assert cfn.describe_stacks(StackName="s")["Stacks"][0]["StackStatus"] == "CREATE_IN_PROGRESS"

    answer = {k: event[k] for k in ("StackId", "RequestId", "LogicalResourceId")}
    answer.update(Status="SUCCESS", PhysicalResourceId="made")
    wrong = dict(answer, RequestId="other")
    assert requests.put(event["ResponseURL"], data=json.dumps(wrong), timeout=10).status_code == 403
    assert requests.put(event["ResponseURL"], data=json.dumps(answer), timeout=10).status_code == 200
    assert requests.put(event["ResponseURL"], data=json.dumps(answer), timeout=10).status_code == 403
    assert settled(cfn, "s") == "CREATE_COMPLETE", failures(cfn, "s")
