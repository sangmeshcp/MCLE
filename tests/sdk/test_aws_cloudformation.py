# verifies(L2): aws/cloudformation: CreateStack, UpdateStack, DeleteStack, DescribeStacks, ListStacks
# verifies(L2): aws/cloudformation: DescribeStackEvents, DescribeStackResource, DescribeStackResources, ListStackResources
# verifies(L2): aws/cloudformation: GetTemplate, GetTemplateSummary, ValidateTemplate, UpdateTerminationProtection
# verifies(L2): aws/cloudformation: CreateChangeSet, DescribeChangeSet, ExecuteChangeSet, DeleteChangeSet, ListChangeSets
# verifies(L2): aws/cloudformation: ListExports, ListImports, CancelUpdateStack, ContinueUpdateRollback
# verifies(L2): aws/iam: UpdateAssumeRolePolicy
# verifies(L1): aws/iam: PassRole
import json
import time

import boto3
import pytest
import requests
from botocore.exceptions import ClientError, WaiterError

from conftest import start

WAIT = {"Delay": 1, "MaxAttempts": 30}
QUICK = {"WaiterConfig": WAIT}


def client(url, name, key="test", secret="test"):
    return boto3.client(name, endpoint_url=url, region_name="us-east-1",
                        aws_access_key_id=key, aws_secret_access_key=secret)


def scoped(sandbox):
    """A client factory that signs for one sandbox."""
    def make(url, name):
        return client(url, name, sandbox["access_key"])
    return make


def trust(service):
    return {"Version": "2012-10-17", "Statement": [
        {"Effect": "Allow", "Principal": {"Service": service}, "Action": "sts:AssumeRole"}]}


def template(**resources):
    return json.dumps({"Resources": resources})


def queue(**props):
    return {"Type": "AWS::SQS::Queue", "Properties": props}


def code(error):
    return error.value.response["Error"]["Code"]


def message(error):
    return error.value.response["Error"]["Message"]


APP = {
    "Description": "app",
    "Parameters": {"Env": {"Type": "String", "AllowedValues": ["dev", "prod"], "Default": "dev"}},
    "Conditions": {"IsProd": {"Fn::Equals": [{"Ref": "Env"}, "prod"]}},
    "Resources": {
        "Bucket": {"Type": "AWS::S3::Bucket", "Properties": {
            "BucketName": {"Fn::Sub": "app-${Env}-${AWS::AccountId}"},
            "VersioningConfiguration": {"Status": "Enabled"},
            "BucketEncryption": {"ServerSideEncryptionConfiguration": [
                {"ServerSideEncryptionByDefault": {"SSEAlgorithm": "AES256"}}]},
            "PublicAccessBlockConfiguration": {"BlockPublicAcls": True},
            "LifecycleConfiguration": {"Rules": [{"Id": "r", "Status": "Enabled", "ExpirationInDays": 3}]},
            "CorsConfiguration": {"CorsRules": [{"AllowedMethods": ["GET"], "AllowedOrigins": ["*"]}]},
            "Tags": [{"Key": "team", "Value": "a"}]}},
        "BucketPolicy": {"Type": "AWS::S3::BucketPolicy", "Properties": {
            "Bucket": {"Ref": "Bucket"}, "PolicyDocument": {"Version": "2012-10-17", "Statement": [
                {"Effect": "Allow", "Principal": "*", "Action": "s3:GetObject",
                 "Resource": {"Fn::Sub": "${Bucket.Arn}/*"}}]}}},
        "Dead": queue(),
        "Work": queue(VisibilityTimeout=45, RedrivePolicy={
            "deadLetterTargetArn": {"Fn::GetAtt": ["Dead", "Arn"]}, "maxReceiveCount": 3}),
        "Topic": {"Type": "AWS::SNS::Topic", "Properties": {"DisplayName": "events"}},
        "Feed": {"Type": "AWS::SNS::Subscription", "Properties": {
            "TopicArn": {"Ref": "Topic"}, "Protocol": "sqs",
            "Endpoint": {"Fn::GetAtt": ["Work", "Arn"]}, "RawMessageDelivery": True}},
        "WorkPolicy": {"Type": "AWS::SQS::QueuePolicy", "Properties": {
            "Queues": [{"Ref": "Work"}], "PolicyDocument": {"Version": "2012-10-17", "Statement": []}}},
        "TopicPolicy": {"Type": "AWS::SNS::TopicPolicy", "Properties": {
            "Topics": [{"Ref": "Topic"}], "PolicyDocument": {"Version": "2012-10-17", "Statement": []}}},
        "Table": {"Type": "AWS::DynamoDB::Table", "Properties": {
            "KeySchema": [{"AttributeName": "pk", "KeyType": "HASH"}],
            "AttributeDefinitions": [{"AttributeName": "pk", "AttributeType": "S"}],
            "BillingMode": "PAY_PER_REQUEST",
            "StreamSpecification": {"StreamViewType": "NEW_IMAGE"},
            "TimeToLiveSpecification": {"AttributeName": "ttl", "Enabled": True}}},
        "Role": {"Type": "AWS::IAM::Role", "Properties": {
            "AssumeRolePolicyDocument": trust("lambda.amazonaws.com"),
            "ManagedPolicyArns": ["arn:aws:iam::aws:policy/service-role/AWSLambdaBasicExecutionRole"],
            "Policies": [{"PolicyName": "inline", "PolicyDocument": {
                "Version": "2012-10-17", "Statement": [{"Effect": "Allow", "Action": "s3:*", "Resource": "*"}]}}]}},
        "Extra": {"Type": "AWS::IAM::Policy", "Properties": {
            "PolicyName": "extra", "Roles": [{"Ref": "Role"}], "PolicyDocument": {
                "Version": "2012-10-17", "Statement": [{"Effect": "Allow", "Action": "sqs:*", "Resource": "*"}]}}},
        "Managed": {"Type": "AWS::IAM::ManagedPolicy", "Properties": {
            "Roles": [{"Ref": "Role"}], "PolicyDocument": {
                "Version": "2012-10-17", "Statement": [{"Effect": "Allow", "Action": "sns:*", "Resource": "*"}]}}},
        "Profile": {"Type": "AWS::IAM::InstanceProfile", "Properties": {"Roles": [{"Ref": "Role"}]}},
        "ProdOnly": {"Type": "AWS::SQS::Queue", "Condition": "IsProd"},
    },
    "Outputs": {
        "BucketArn": {"Value": {"Fn::GetAtt": ["Bucket", "Arn"]}, "Export": {"Name": {"Fn::Sub": "${AWS::StackName}-bucket"}}},
        "Queue": {"Value": {"Ref": "Work"}},
        "Stream": {"Value": {"Fn::GetAtt": ["Table", "StreamArn"]}},
        "Table": {"Value": {"Ref": "Table"}},
        "Role": {"Value": {"Ref": "Role"}},
        "Topic": {"Value": {"Ref": "Topic"}},
    },
}


def test_stack_lifecycle_creates_real_resources(sandbox):
    url, sb = sandbox
    client = scoped(sb)
    cfn = client(url, "cloudformation")
    body = json.dumps(APP)
    with pytest.raises(ClientError) as e:
        cfn.create_stack(StackName="app", TemplateBody=body)
    assert code(e) == "InsufficientCapabilitiesException"
    stack_id = cfn.create_stack(StackName="app", TemplateBody=body, Capabilities=["CAPABILITY_IAM"],
                                Tags=[{"Key": "stack", "Value": "s"}])["StackId"]
    cfn.get_waiter("stack_create_complete").wait(StackName="app", **QUICK)
    stack = cfn.describe_stacks(StackName="app")["Stacks"][0]
    out = {o["OutputKey"]: o["OutputValue"] for o in stack["Outputs"]}
    assert out["BucketArn"] == "arn:aws:s3:::app-dev-000000000000"
    assert stack["Parameters"] == [{"ParameterKey": "Env", "ParameterValue": "dev"}]

    s3, sqs, sns, ddb, iam = (client(url, n) for n in ("s3", "sqs", "sns", "dynamodb", "iam"))
    bucket = "app-dev-000000000000"
    assert s3.get_bucket_versioning(Bucket=bucket)["Status"] == "Enabled"
    assert s3.get_bucket_lifecycle_configuration(Bucket=bucket)["Rules"][0]["Expiration"]["Days"] == 3
    assert s3.get_bucket_cors(Bucket=bucket)["CORSRules"][0]["AllowedMethods"] == ["GET"]
    assert {t["Key"] for t in s3.get_bucket_tagging(Bucket=bucket)["TagSet"]} == {"team", "stack"}
    assert s3.get_public_access_block(Bucket=bucket)["PublicAccessBlockConfiguration"]["BlockPublicAcls"]
    assert "s3:GetObject" in s3.get_bucket_policy(Bucket=bucket)["Policy"]
    attrs = sqs.get_queue_attributes(QueueUrl=out["Queue"], AttributeNames=["All"])["Attributes"]
    assert attrs["VisibilityTimeout"] == "45" and "maxReceiveCount" in attrs["RedrivePolicy"]
    sns.publish(TopicArn=out["Topic"], Message="hello")
    got = sqs.receive_message(QueueUrl=out["Queue"])["Messages"]
    assert got[0]["Body"] == "hello"
    table = ddb.describe_table(TableName=out["Table"])["Table"]
    assert table["LatestStreamArn"] == out["Stream"]
    assert ddb.describe_time_to_live(TableName=out["Table"])["TimeToLiveDescription"]["TimeToLiveStatus"] == "ENABLED"
    assert len(iam.list_attached_role_policies(RoleName=out["Role"])["AttachedPolicies"]) == 2
    assert sorted(iam.list_role_policies(RoleName=out["Role"])["PolicyNames"]) == ["extra", "inline"]

    resources = cfn.list_stack_resources(StackName="app")["StackResourceSummaries"]
    assert len(resources) == len(APP["Resources"]) - 1
    assert {r["ResourceStatus"] for r in resources} == {"CREATE_COMPLETE"}
    one = cfn.describe_stack_resource(StackName="app", LogicalResourceId="Work")["StackResourceDetail"]
    assert one["PhysicalResourceId"] == out["Queue"]
    by_physical = cfn.describe_stack_resources(PhysicalResourceId=out["Queue"])["StackResources"]
    assert len(by_physical) == len(resources)
    events = cfn.describe_stack_events(StackName="app")["StackEvents"]
    assert events[0]["ResourceStatus"] == "CREATE_COMPLETE" and events[0]["LogicalResourceId"] == "app"
    assert cfn.get_template(StackName="app")["TemplateBody"]["Description"] == "app"
    assert cfn.list_exports()["Exports"][0]["Name"] == "app-bucket"
    assert [s["StackName"] for s in cfn.list_stacks()["StackSummaries"]] == ["app"]

    with pytest.raises(ClientError) as e:
        cfn.update_stack(StackName="app", TemplateBody=body, Capabilities=["CAPABILITY_IAM"],
                         Tags=[{"Key": "stack", "Value": "s"}])
    assert message(e) == "No updates are to be performed."
    changed = json.loads(body)
    changed["Resources"]["Work"]["Properties"]["VisibilityTimeout"] = 60
    del changed["Resources"]["TopicPolicy"]
    changed["Resources"]["Role"]["Properties"]["AssumeRolePolicyDocument"] = trust("events.amazonaws.com")
    cfn.update_stack(StackName="app", TemplateBody=json.dumps(changed), Capabilities=["CAPABILITY_IAM"])
    cfn.get_waiter("stack_update_complete").wait(StackName="app", **QUICK)
    attrs = sqs.get_queue_attributes(QueueUrl=out["Queue"], AttributeNames=["All"])["Attributes"]
    assert attrs["VisibilityTimeout"] == "60"
    assumed = iam.get_role(RoleName=out["Role"])["Role"]["AssumeRolePolicyDocument"]
    assert assumed["Statement"][0]["Principal"]["Service"] == "events.amazonaws.com"

    cfn.delete_stack(StackName="app")
    cfn.get_waiter("stack_delete_complete").wait(StackName=stack_id, **QUICK)
    assert "Contents" not in s3.list_buckets() and s3.list_buckets()["Buckets"] == []
    assert sqs.list_queues().get("QueueUrls", []) == []
    assert sns.list_topics()["Topics"] == [] and ddb.list_tables()["TableNames"] == []
    assert iam.list_roles()["Roles"] == [] and iam.list_policies(Scope="Local")["Policies"] == []
    assert cfn.describe_stacks()["Stacks"] == []
    cfn.delete_stack(StackName="app")


@pytest.mark.parametrize("resource,expected", [
    ({"Type": "AWS::EC2::Instance"}, "Unrecognized resource types: [AWS::EC2::Instance]"),
    ({"Type": "AWS::SQS::Queue", "Properties": {"NoSuch": 1}}, "does not support the property /NoSuch"),
    ({"Type": "AWS::SQS::Queue", "Properties": {"VisibilityTimeout": "soon"}}, "VisibilityTimeout"),
    ({"Type": "AWS::SQS::Queue", "Properties": {"QueueName": {"Fn::Cidr": ["a", 1]}}}, "does not support Fn::Cidr"),
    ({"Type": "AWS::SQS::Queue", "Properties": {"QueueName": {"Ref": "Nope"}}}, "Unresolved resource dependencies [Nope]"),
    ({"Type": "AWS::SQS::Queue", "Properties": {"QueueName": {"Fn::GetAtt": ["First", "Size"]}}}, "does not support attribute type Size"),
    ({"Type": "AWS::SQS::Queue", "DeletionPolicy": "Snapshot"}, "DeletionPolicy Snapshot"),
    ({"Type": "AWS::SQS::Queue", "UpdatePolicy": {}}, "UpdatePolicy"),
], ids=["type", "property", "kind", "intrinsic", "ref", "attribute", "policy", "key"])
def test_unsupported_templates_create_nothing(sandbox, resource, expected):
    url, sb = sandbox
    client = scoped(sb)
    cfn, sqs = client(url, "cloudformation"), client(url, "sqs")
    body = template(First=queue(QueueName="first"), Second=resource)
    with pytest.raises(ClientError) as e:
        cfn.create_stack(StackName="bad", TemplateBody=body)
    assert code(e) == "ValidationError" and expected in message(e)
    with pytest.raises(ClientError):
        cfn.create_change_set(StackName="bad", ChangeSetName="c", ChangeSetType="CREATE", TemplateBody=body)
    assert sqs.list_queues().get("QueueUrls", []) == []
    with pytest.raises(ClientError):
        cfn.describe_stacks(StackName="bad")


def test_unsupported_arguments_and_template_sections(sandbox):
    url, sb = sandbox
    client = scoped(sb)
    cfn = client(url, "cloudformation")
    body = template(Q=queue())
    with pytest.raises(ClientError) as e:
        cfn.create_stack(StackName="x", TemplateBody=body, NotificationARNs=["arn:aws:sns:us-east-1:000000000000:t"])
    assert "NotificationARNs" in message(e)
    with pytest.raises(ClientError) as e:
        cfn.create_stack(StackName="x", TemplateBody=json.dumps({"Transform": "AWS::Serverless-2016-10-31", "Resources": {"Q": queue()}}))
    assert "transforms" in message(e)
    with pytest.raises(ClientError) as e:
        cfn.create_stack(StackName="x", TemplateURL="https://example.com/t.json")
    assert "TemplateURL" in message(e)
    with pytest.raises(ClientError) as e:
        cfn.validate_template(TemplateBody="{}")
    assert code(e) == "ValidationError"


def test_validate_summary_and_template_url(sandbox):
    url, sb = sandbox
    client = scoped(sb)
    cfn, s3 = client(url, "cloudformation"), client(url, "s3")
    body = json.dumps({"Parameters": {"Name": {"Type": "String", "Default": "q1", "AllowedPattern": "[a-z0-9]{1,5}"}},
                       "Resources": {"Q": queue(QueueName={"Ref": "Name"})}})
    assert cfn.validate_template(TemplateBody=body)["Parameters"][0]["DefaultValue"] == "q1"
    summary = cfn.get_template_summary(TemplateBody=body)
    assert summary["ResourceTypes"] == ["AWS::SQS::Queue"] and summary["Parameters"][0]["ParameterType"] == "String"
    s3.create_bucket(Bucket="templates")
    s3.put_object(Bucket="templates", Key="a/t.json", Body=body)
    with pytest.raises(ClientError) as e:
        cfn.create_stack(StackName="u", TemplateURL=f"{url}/templates/a/t.json",
                         Parameters=[{"ParameterKey": "Name", "ParameterValue": "toolongname"}])
    assert "AllowedPattern" in message(e)
    cfn.create_stack(StackName="u", TemplateURL=f"{url}/templates/a/t.json")
    cfn.get_waiter("stack_create_complete").wait(StackName="u", **QUICK)
    assert client(url, "sqs").get_queue_url(QueueName="q1")


def test_failed_create_and_update_roll_back(sandbox):
    url, sb = sandbox
    client = scoped(sb)
    cfn, sqs = client(url, "cloudformation"), client(url, "sqs")
    sqs.create_queue(QueueName="taken")
    body = template(A=queue(QueueName="made"), B={**queue(QueueName="taken"), "DependsOn": "A"})
    cfn.create_stack(StackName="roll", TemplateBody=body)
    with pytest.raises(WaiterError):
        cfn.get_waiter("stack_create_complete").wait(StackName="roll", **QUICK)
    assert settled(cfn, "roll") == "ROLLBACK_COMPLETE"
    reasons = [e.get("ResourceStatusReason", "") for e in cfn.describe_stack_events(StackName="roll")["StackEvents"]]
    assert any("already exists" in r for r in reasons)
    assert [u.rsplit("/", 1)[1] for u in sqs.list_queues()["QueueUrls"]] == ["taken"]
    cfn.delete_stack(StackName="roll")

    cfn.create_stack(StackName="up", TemplateBody=template(A=queue(QueueName="keep", VisibilityTimeout=10)))
    cfn.get_waiter("stack_create_complete").wait(StackName="up", **QUICK)
    cfn.update_stack(StackName="up", TemplateBody=template(
        A=queue(QueueName="keep", VisibilityTimeout=20),
        B={**queue(QueueName="taken"), "DependsOn": "A"}))
    assert settled(cfn, "up") == "UPDATE_ROLLBACK_COMPLETE"
    url_keep = sqs.get_queue_url(QueueName="keep")["QueueUrl"]
    assert sqs.get_queue_attributes(QueueUrl=url_keep, AttributeNames=["VisibilityTimeout"])["Attributes"]["VisibilityTimeout"] == "10"


def test_replacement_and_deletion_policies(sandbox):
    url, sb = sandbox
    client = scoped(sb)
    cfn, sqs = client(url, "cloudformation"), client(url, "sqs")

    def names():
        return sorted(u.rsplit("/", 1)[1] for u in sqs.list_queues().get("QueueUrls", []))

    cfn.create_stack(StackName="r", TemplateBody=template(
        A=queue(QueueName="old"), Kept={**queue(QueueName="kept"), "DeletionPolicy": "Retain"}))
    cfn.get_waiter("stack_create_complete").wait(StackName="r", **QUICK)
    cfn.update_stack(StackName="r", TemplateBody=template(
        A=queue(QueueName="new"), Kept={**queue(QueueName="kept"), "DeletionPolicy": "Retain"}))
    cfn.get_waiter("stack_update_complete").wait(StackName="r", **QUICK)
    assert names() == ["kept", "new"]
    cfn.update_termination_protection(StackName="r", EnableTerminationProtection=True)
    with pytest.raises(ClientError) as e:
        cfn.delete_stack(StackName="r")
    assert "TerminationProtection" in message(e)
    cfn.update_termination_protection(StackName="r", EnableTerminationProtection=False)
    stack_id = cfn.describe_stacks(StackName="r")["Stacks"][0]["StackId"]
    cfn.delete_stack(StackName="r")
    cfn.get_waiter("stack_delete_complete").wait(StackName=stack_id, **QUICK)
    assert names() == ["kept"]


def test_change_sets_and_imports(sandbox):
    url, sb = sandbox
    client = scoped(sb)
    cfn = client(url, "cloudformation")
    base = json.dumps({"Resources": {"Q": queue()}, "Outputs": {"Q": {"Value": {"Ref": "Q"}, "Export": {"Name": "shared"}}}})
    made = cfn.create_change_set(StackName="base", ChangeSetName="first", ChangeSetType="CREATE", TemplateBody=base)
    cfn.get_waiter("change_set_create_complete").wait(ChangeSetName=made["Id"], **QUICK)
    described = cfn.describe_change_set(ChangeSetName=made["Id"])
    assert [c["ResourceChange"]["Action"] for c in described["Changes"]] == ["Add"]
    assert cfn.describe_stacks(StackName="base")["Stacks"][0]["StackStatus"] == "REVIEW_IN_PROGRESS"
    cfn.create_change_set(StackName="base", ChangeSetName="other", ChangeSetType="CREATE", TemplateBody=base)
    assert len(cfn.list_change_sets(StackName="base")["Summaries"]) == 2
    cfn.delete_change_set(StackName="base", ChangeSetName="other")
    cfn.execute_change_set(ChangeSetName=made["Id"])
    cfn.get_waiter("stack_create_complete").wait(StackName="base", **QUICK)

    same = cfn.create_change_set(StackName="base", ChangeSetName="same", TemplateBody=base)
    empty = cfn.describe_change_set(ChangeSetName=same["Id"])
    assert empty["Status"] == "FAILED" and "didn't contain changes" in empty["StatusReason"]
    with pytest.raises(ClientError) as e:
        cfn.execute_change_set(ChangeSetName=same["Id"])
    assert code(e) == "InvalidChangeSetStatus"
    with pytest.raises(ClientError) as e:
        cfn.describe_change_set(StackName="base", ChangeSetName="missing")
    assert code(e) == "ChangeSetNotFound"

    user = template(P={"Type": "AWS::SQS::QueuePolicy", "Properties": {
        "Queues": [{"Fn::ImportValue": "shared"}], "PolicyDocument": {"Version": "2012-10-17", "Statement": []}}})
    cfn.create_stack(StackName="user", TemplateBody=user)
    cfn.get_waiter("stack_create_complete").wait(StackName="user", **QUICK)
    assert cfn.list_imports(ExportName="shared")["Imports"] == ["user"]
    with pytest.raises(ClientError) as e:
        cfn.delete_stack(StackName="base")
    assert "in use by user" in message(e)


@pytest.fixture(scope="module")
def enforcing():
    yield from start({"MCLE_IAM": "enforce"})


def allow(*actions, resource="*"):
    return {"Effect": "Allow", "Action": list(actions), "Resource": resource}


def user_with(url, name, *statements):
    iam = client(url, "iam")
    iam.create_user(UserName=name)
    iam.put_user_policy(UserName=name, PolicyName="p", PolicyDocument=json.dumps(
        {"Version": "2012-10-17", "Statement": list(statements)}))
    k = iam.create_access_key(UserName=name)["AccessKey"]
    return client(url, "cloudformation", k["AccessKeyId"], k["SecretAccessKey"])


def settled(cfn, name):
    deadline = time.time() + 20
    while time.time() < deadline:
        status = cfn.describe_stacks(StackName=name)["Stacks"][0]["StackStatus"]
        if not status.endswith("_IN_PROGRESS"):
            return status
        time.sleep(0.01)
    raise AssertionError("still in progress")


def test_enforce_a_stack_can_do_no_more_than_its_caller_or_role(enforcing):
    url = enforcing
    iam, sqs = client(url, "iam"), client(url, "sqs")
    body = template(Q=queue(QueueName="scoped"))

    nobody = user_with(url, "nobody", allow("sqs:*"))
    with pytest.raises(ClientError) as e:
        nobody.create_stack(StackName="n", TemplateBody=body)
    assert code(e) == "AccessDenied"

    dev = user_with(url, "dev", allow("cloudformation:*", resource="arn:aws:cloudformation:*:*:stack/dev-*/*"))
    with pytest.raises(ClientError) as e:
        dev.create_stack(StackName="prod-x", TemplateBody=body)
    assert code(e) == "AccessDenied"
    dev.create_stack(StackName="dev-x", TemplateBody=body)
    assert settled(dev, "dev-x") == "ROLLBACK_COMPLETE"
    reasons = " ".join(e.get("ResourceStatusReason", "") for e in dev.describe_stack_events(StackName="dev-x")["StackEvents"])
    assert "not authorized to perform: sqs:" in reasons
    assert sqs.list_queues().get("QueueUrls", []) == []

    role = iam.create_role(RoleName="deploy", AssumeRolePolicyDocument=json.dumps(trust("cloudformation.amazonaws.com")))["Role"]["Arn"]
    iam.put_role_policy(RoleName="deploy", PolicyName="p", PolicyDocument=json.dumps(
        {"Version": "2012-10-17", "Statement": [allow("sqs:*")]}))
    other = iam.create_role(RoleName="other", AssumeRolePolicyDocument=json.dumps(trust("lambda.amazonaws.com")))["Role"]["Arn"]

    with pytest.raises(ClientError) as e:
        dev.create_stack(StackName="dev-y", TemplateBody=body, RoleARN=role)
    assert code(e) == "AccessDenied" and "iam:PassRole" in message(e)

    passer = user_with(url, "passer", allow("cloudformation:*"), {
        **allow("iam:PassRole", resource=role),
        "Condition": {"StringEquals": {"iam:PassedToService": "cloudformation.amazonaws.com"}}},
        allow("iam:PassRole", resource=other))
    with pytest.raises(ClientError) as e:
        passer.create_stack(StackName="bad-trust", TemplateBody=body, RoleARN=other)
    assert "cannot be assumed" in message(e)
    passer.create_stack(StackName="ok", TemplateBody=body, RoleARN=role)
    assert settled(passer, "ok") == "CREATE_COMPLETE"
    # The role, not the caller, is what creates; it may not make topics.
    passer.update_stack(StackName="ok", TemplateBody=template(
        Q=queue(QueueName="scoped"), T={"Type": "AWS::SNS::Topic"}))
    assert settled(passer, "ok") == "UPDATE_ROLLBACK_COMPLETE"
    assert client(url, "sns").list_topics()["Topics"] == []
    passer.delete_stack(StackName="ok")
    eventually(lambda: not sqs.list_queues().get("QueueUrls"))
    assert sqs.list_queues().get("QueueUrls", []) == []


def test_pass_role_is_not_an_api(sandbox):
    url, sb = sandbox
    client = scoped(sb)
    import requests
    r = requests.post(f"{url}/_mcle/iam/pass-role", headers={"x-mcle-depth": "1"}, timeout=10)
    assert r.status_code >= 400


@pytest.fixture
def faulty():
    """A server of its own, so that injected faults reach no other test."""
    yield from start()


def fault(url, op, **rule):
    rule = {"service": "sqs", "op": op, **rule}
    requests.post(f"{url}/_mcle/faults", json=rule, timeout=10).raise_for_status()


def broken(url, op):
    fault(url, op, error={"code": "InternalError", "status": 500, "message": "injected"})


def heal(url):
    requests.delete(f"{url}/_mcle/faults", timeout=10).raise_for_status()


def eventually(check):
    deadline = time.time() + 20
    while not check():
        assert time.time() < deadline
        time.sleep(0.02)


def queues(url):
    return sorted(u.rsplit("/", 1)[1] for u in client(url, "sqs").list_queues().get("QueueUrls", []))


def visibility(url, name):
    sqs = client(url, "sqs")
    queue_url = sqs.get_queue_url(QueueName=name)["QueueUrl"]
    return sqs.get_queue_attributes(QueueUrl=queue_url, AttributeNames=["VisibilityTimeout"])["Attributes"]["VisibilityTimeout"]


def test_failures_during_rollback_and_delete(faulty):
    url = faulty
    cfn = client(url, "cloudformation")
    # A rollback that cannot delete leaves ROLLBACK_FAILED.
    client(url, "sqs").create_queue(QueueName="taken")
    broken(url, "DeleteQueue")
    cfn.create_stack(StackName="r", TemplateBody=template(
        A=queue(QueueName="a"), B={**queue(QueueName="taken"), "DependsOn": "A"}))
    assert settled(cfn, "r") == "ROLLBACK_FAILED"
    with pytest.raises(ClientError):
        cfn.update_stack(StackName="r", TemplateBody=template(A=queue()))
    cfn.delete_stack(StackName="r")
    assert settled(cfn, "r") == "DELETE_FAILED"
    heal(url)
    cfn.delete_stack(StackName="r")
    eventually(lambda: not cfn.describe_stacks()["Stacks"])
    assert queues(url) == ["taken"]

    # A rollback that cannot restore leaves UPDATE_ROLLBACK_FAILED until it can, or skips it.
    before = template(A=queue(QueueName="keep", VisibilityTimeout=10))
    after = template(A=queue(QueueName="keep", VisibilityTimeout=20),
                     B={"Type": "AWS::SNS::Topic", "DependsOn": "A"})
    cfn.create_stack(StackName="u", TemplateBody=before)
    assert settled(cfn, "u") == "CREATE_COMPLETE"
    for skip in (False, True):
        # B fails late, which leaves time to break the way back.
        fault(url, "CreateTopic", service="sns", latency_ms=600,
              error={"code": "InternalError", "status": 500, "message": "injected"})
        cfn.update_stack(StackName="u", TemplateBody=after)
        eventually(lambda: visibility(url, "keep") == "20")
        broken(url, "SetQueueAttributes")
        assert settled(cfn, "u") == "UPDATE_ROLLBACK_FAILED"
        cfn.continue_update_rollback(StackName="u")
        assert settled(cfn, "u") == "UPDATE_ROLLBACK_FAILED"
        if skip:
            cfn.continue_update_rollback(StackName="u", ResourcesToSkip=["A"])
            assert settled(cfn, "u") == "UPDATE_ROLLBACK_COMPLETE"
            assert visibility(url, "keep") == "20"
            heal(url)
        else:
            heal(url)
            cfn.continue_update_rollback(StackName="u")
            assert settled(cfn, "u") == "UPDATE_ROLLBACK_COMPLETE"
            assert visibility(url, "keep") == "10"
    # A failed delete keeps the stack, and the resource can then be retained.
    broken(url, "DeleteQueue")
    cfn.delete_stack(StackName="u")
    assert settled(cfn, "u") == "DELETE_FAILED"
    heal(url)
    stack_id = cfn.describe_stacks(StackName="u")["Stacks"][0]["StackId"]
    cfn.delete_stack(StackName="u", RetainResources=["A"])
    cfn.get_waiter("stack_delete_complete").wait(StackName=stack_id, **QUICK)
    assert queues(url) == ["keep", "taken"]


def test_cancel_and_resume_after_a_state_import(faulty):
    url = faulty
    cfn = client(url, "cloudformation")
    cfn.create_stack(StackName="c", TemplateBody=template(A=queue(QueueName="a")))
    assert settled(cfn, "c") == "CREATE_COMPLETE"
    fault(url, "CreateQueue", latency_ms=800)
    cfn.update_stack(StackName="c", TemplateBody=template(A=queue(QueueName="a"), B=queue(QueueName="b")))
    cfn.cancel_update_stack(StackName="c")
    assert settled(cfn, "c") == "UPDATE_ROLLBACK_COMPLETE"
    assert queues(url) == ["a"]
    heal(url)

    # A snapshot taken while B is being created finishes where it is restored.
    fault(url, "CreateQueue", latency_ms=3000)
    cfn.create_stack(StackName="s", TemplateBody=template(
        First=queue(QueueName="first"), Second={**queue(QueueName="second"), "DependsOn": "First"}))
    eventually(lambda: "first" in queues(url))
    snapshot = requests.get(f"{url}/_mcle/state/export", timeout=10).content
    server = start()
    other = next(server)
    try:
        requests.post(f"{other}/_mcle/state/import", data=snapshot, timeout=10).raise_for_status()
        restored = client(other, "cloudformation")
        assert settled(restored, "s") == "CREATE_COMPLETE"
        assert {"first", "second"} <= set(queues(other))
    finally:
        next(server, None)


def test_change_sets_name_the_properties_that_change(sandbox):
    url, sb = sandbox
    cfn = scoped(sb)(url, "cloudformation")
    cfn.create_stack(StackName="s", TemplateBody=template(Q=queue(QueueName="a", DelaySeconds=1)))
    assert settled(cfn, "s") == "CREATE_COMPLETE"
    made = cfn.create_change_set(StackName="s", ChangeSetName="c",
                                 TemplateBody=template(Q=queue(QueueName="b", DelaySeconds=1)))
    change = cfn.describe_change_set(ChangeSetName=made["Id"])["Changes"][0]["ResourceChange"]
    assert change["Scope"] == ["Properties"] and change["Replacement"] == "True"
    assert [(d["Target"]["Name"], d["Target"]["RequiresRecreation"]) for d in change["Details"]] == [("QueueName", "Always")]
    cfn.delete_change_set(StackName="s", ChangeSetName="c")
    cfn.delete_change_set(StackName="s", ChangeSetName="c")


def test_the_arguments_cdk_sends(sandbox):
    url, sb = sandbox
    cfn = scoped(sb)(url, "cloudformation")
    # Older SDKs do not know DeploymentConfig.
    newer = "DeploymentConfig" in cfn.meta.service_model.operation_model("CreateChangeSet").input_shape.members
    mode = {"DeploymentConfig": {"Mode": "STANDARD"}} if newer else {}
    made = cfn.create_change_set(
        StackName="s", ChangeSetName="cdk-deploy-change-set", ChangeSetType="CREATE",
        TemplateBody=template(Q=queue(QueueName="q")), ClientToken="create-1",
        ImportExistingResources=True, IncludeNestedStacks=True, **mode)
    cfn.get_waiter("change_set_create_complete").wait(ChangeSetName=made["Id"], **QUICK)
    cfn.execute_change_set(ChangeSetName=made["Id"])
    assert settled(cfn, "s") == "CREATE_COMPLETE"
    if newer:
        with pytest.raises(ClientError) as e:
            cfn.update_stack(StackName="s", UsePreviousTemplate=True, DeploymentConfig={"DisableRollback": True})
        assert "DeploymentConfig" in message(e)
