# verifies(L2): aws/cloudcontrol: CreateResource, UpdateResource, DeleteResource, GetResource, ListResources
# verifies(L2): aws/cloudcontrol: GetResourceRequestStatus, ListResourceRequests, CancelResourceRequest
"""Cloud Control over boto3; each service's own client checks what it did."""
import io
import json
import time
import uuid
import zipfile

import pytest
from botocore.exceptions import ClientError

from conftest import start
from test_aws_iam_resources import allowed, client, user

TRUST = {"Version": "2012-10-17", "Statement": [
    {"Effect": "Allow", "Principal": {"Service": "lambda.amazonaws.com"}, "Action": "sts:AssumeRole"}]}
ALLOW = {"Version": "2012-10-17", "Statement": [{"Effect": "Allow", "Action": "s3:GetObject", "Resource": "*"}]}


def code(error):
    return error.value.response["Error"]["Code"]


def done(cc, answer):
    event = answer["ProgressEvent"]
    for _ in range(600):
        if event["OperationStatus"] not in ("PENDING", "IN_PROGRESS"):
            return event
        time.sleep(0.05)
        event = cc.get_resource_request_status(RequestToken=event["RequestToken"])["ProgressEvent"]
    raise AssertionError(event)


def succeed(cc, answer):
    event = done(cc, answer)
    assert event["OperationStatus"] == "SUCCESS", event.get("StatusMessage")
    return event


def get(cc, kind, identifier):
    got = cc.get_resource(TypeName=kind, Identifier=identifier)["ResourceDescription"]
    return json.loads(got["Properties"])


def listed(cc, kind):
    ids, token = [], {}
    while True:
        page = cc.list_resources(TypeName=kind, MaxResults=2, **token)
        ids += [d["Identifier"] for d in page["ResourceDescriptions"]]
        if "NextToken" not in page:
            return ids
        token = {"NextToken": page["NextToken"]}


def patch(*ops):
    return json.dumps([{"op": o, "path": p, **({} if o == "remove" else {"value": v})} for o, p, v in ops])


def cycle(cc, kind, desired, change=None, expect=None):
    """Create, read back, list, change and delete one resource."""
    made = succeed(cc, cc.create_resource(TypeName=kind, DesiredState=json.dumps(desired)))
    identifier = made["Identifier"]
    model = get(cc, kind, identifier)
    assert json.loads(made["ResourceModel"]) == model
    assert identifier in listed(cc, kind)
    if change:
        succeed(cc, cc.update_resource(TypeName=kind, Identifier=identifier, PatchDocument=patch(*change)))
        after = get(cc, kind, identifier)
        for key, value in expect.items():
            assert after.get(key) == value, (key, after)
    succeed(cc, cc.delete_resource(TypeName=kind, Identifier=identifier))
    assert identifier not in listed(cc, kind)
    with pytest.raises(ClientError) as e:
        cc.get_resource(TypeName=kind, Identifier=identifier)
    assert code(e) == "ResourceNotFoundException"
    return model


def has(model, **expected):
    for key, value in expected.items():
        assert model.get(key) == value, (key, model)


def tags(**pairs):
    return [{"Key": k, "Value": v} for k, v in pairs.items()]


def test_storage_and_messaging_types(mcle):
    cc = client(mcle, "cloudcontrol")
    bucket = f"cc-{uuid.uuid4().hex[:12]}"
    model = cycle(cc, "AWS::S3::Bucket", {
        "BucketName": bucket, "Tags": tags(team="a"),
        "VersioningConfiguration": {"Status": "Enabled"},
        "CorsConfiguration": {"CorsRules": [{"AllowedMethods": ["GET"], "AllowedOrigins": ["*"], "MaxAge": 60}]},
        "LifecycleConfiguration": {"Rules": [{"Id": "r", "Status": "Enabled", "Prefix": "tmp/", "ExpirationInDays": 3}]},
        "PublicAccessBlockConfiguration": {"BlockPublicAcls": True, "BlockPublicPolicy": True,
                                           "IgnorePublicAcls": True, "RestrictPublicBuckets": True},
    }, [("replace", "/VersioningConfiguration/Status", "Suspended")],
        {"VersioningConfiguration": {"Status": "Suspended"}, "Tags": tags(team="a")})
    has(model, BucketName=bucket, Arn=f"arn:aws:s3:::{bucket}", Tags=tags(team="a"),
        CorsConfiguration={"CorsRules": [{"AllowedMethods": ["GET"], "AllowedOrigins": ["*"], "MaxAge": 60}]},
        LifecycleConfiguration={"Rules": [{"Id": "r", "Status": "Enabled", "Prefix": "tmp/", "ExpirationInDays": 3}]})
    assert model["PublicAccessBlockConfiguration"]["BlockPublicAcls"] is True

    model = cycle(cc, "AWS::SQS::Queue", {"QueueName": "cc-queue", "VisibilityTimeout": 45, "Tags": tags(a="1")},
                  [("replace", "/VisibilityTimeout", 60)], {"VisibilityTimeout": 60})
    has(model, QueueName="cc-queue", VisibilityTimeout=45, Tags=tags(a="1"))
    assert model["Arn"].endswith(":cc-queue")

    model = cycle(cc, "AWS::SNS::Topic", {"TopicName": "cc-topic", "DisplayName": "one"},
                  [("replace", "/DisplayName", "two")], {"DisplayName": "two"})
    has(model, TopicName="cc-topic", DisplayName="one")

    model = cycle(cc, "AWS::DynamoDB::Table", {
        "TableName": "cc-table", "BillingMode": "PAY_PER_REQUEST",
        "KeySchema": [{"AttributeName": "id", "KeyType": "HASH"}],
        "AttributeDefinitions": [{"AttributeName": "id", "AttributeType": "S"}],
    }, [("add", "/TimeToLiveSpecification", {"AttributeName": "ttl", "Enabled": True})],
        {"TimeToLiveSpecification": {"AttributeName": "ttl", "Enabled": True}})
    has(model, BillingMode="PAY_PER_REQUEST", KeySchema=[{"AttributeName": "id", "KeyType": "HASH"}])


def test_identity_compute_and_the_rest(mcle):
    cc = client(mcle, "cloudcontrol")
    iam = client(mcle, "iam")
    model = cycle(cc, "AWS::IAM::ManagedPolicy", {"ManagedPolicyName": "cc-managed", "PolicyDocument": ALLOW})
    has(model, ManagedPolicyName="cc-managed", PolicyDocument=ALLOW)

    model = cycle(cc, "AWS::IAM::Role", {
        "RoleName": "cc-role", "AssumeRolePolicyDocument": TRUST,
        "Policies": [{"PolicyName": "inline", "PolicyDocument": ALLOW}],
    }, [("add", "/Description", "changed")], {"Description": "changed"})
    has(model, RoleName="cc-role", AssumeRolePolicyDocument=TRUST,
        Policies=[{"PolicyName": "inline", "PolicyDocument": ALLOW}])

    role = iam.create_role(RoleName="cc-lambda", AssumeRolePolicyDocument=json.dumps(TRUST))["Role"]["Arn"]
    archive = io.BytesIO()
    with zipfile.ZipFile(archive, "w") as z:
        z.writestr("index.py", "def handler(e, c):\n    return e\n")
    model = cycle(cc, "AWS::Lambda::Function", {
        "FunctionName": "cc-fn", "Runtime": "python3.12", "Handler": "index.handler", "Role": role,
        "Code": {"ZipFile": "def handler(e, c):\n    return e\n"}, "Environment": {"Variables": {"A": "1"}},
    }, [("add", "/Timeout", 9)], {"Timeout": 9, "Environment": {"Variables": {"A": "1"}}})
    has(model, FunctionName="cc-fn", Runtime="python3.12", Role=role)
    assert "Code" not in model

    model = cycle(cc, "AWS::Logs::LogGroup", {"LogGroupName": "/cc/group", "RetentionInDays": 7},
                  [("replace", "/RetentionInDays", 14)], {"RetentionInDays": 14})
    has(model, RetentionInDays=7)

    model = cycle(cc, "AWS::SSM::Parameter", {"Name": "cc-param", "Type": "String", "Value": "1", "Tags": {"a": "b"}},
                  [("replace", "/Value", "2")], {"Value": "2", "Tags": {"a": "b"}})
    has(model, Value="1", Type="String")

    model = cycle(cc, "AWS::SecretsManager::Secret", {"Name": "cc-secret", "SecretString": "s3cr3t"},
                  [("add", "/Description", "d")], {"Description": "d"})
    has(model, Name="cc-secret")
    assert "SecretString" not in model

    model = cycle(cc, "AWS::KMS::Key", {"Description": "cc key", "EnableKeyRotation": True},
                  [("replace", "/Description", "new")], {"Description": "new", "EnableKeyRotation": True})
    has(model, Description="cc key", Enabled=True)

    queue = client(mcle, "sqs").create_queue(QueueName="cc-target")["QueueUrl"]
    target = client(mcle, "sqs").get_queue_attributes(QueueUrl=queue, AttributeNames=["QueueArn"])
    targets = [{"Id": "q", "Arn": target["Attributes"]["QueueArn"]}]
    model = cycle(cc, "AWS::Events::Rule", {"Name": "cc-rule", "ScheduleExpression": "rate(1 hour)", "Targets": targets},
                  [("replace", "/ScheduleExpression", "rate(2 hours)")],
                  {"ScheduleExpression": "rate(2 hours)", "Targets": targets})
    has(model, Name="cc-rule", State="ENABLED", Targets=targets)

    lifecycle = json.dumps({"rules": [{"rulePriority": 1, "selection": {
        "tagStatus": "untagged", "countType": "imageCountMoreThan", "countNumber": 1}, "action": {"type": "expire"}}]})
    model = cycle(cc, "AWS::ECR::Repository", {"RepositoryName": "cc-repo", "ImageTagMutability": "IMMUTABLE"},
                  [("add", "/LifecyclePolicy", {"LifecyclePolicyText": lifecycle})],
                  {"LifecyclePolicy": {"LifecyclePolicyText": lifecycle}})
    has(model, RepositoryName="cc-repo", ImageTagMutability="IMMUTABLE")


def test_requests_and_what_is_refused(mcle):
    cc = client(mcle, "cloudcontrol")
    desired = json.dumps({"QueueName": "cc-once"})
    first = succeed(cc, cc.create_resource(TypeName="AWS::SQS::Queue", DesiredState=desired, ClientToken="once"))
    again = cc.create_resource(TypeName="AWS::SQS::Queue", DesiredState=desired, ClientToken="once")
    assert again["ProgressEvent"]["RequestToken"] == first["RequestToken"]
    with pytest.raises(ClientError) as e:
        cc.create_resource(TypeName="AWS::SNS::Topic", DesiredState="{}", ClientToken="once")
    assert code(e) == "ClientTokenConflictException"

    taken = done(cc, cc.create_resource(TypeName="AWS::SQS::Queue", DesiredState=desired))
    assert (taken["OperationStatus"], taken["ErrorCode"]) == ("FAILED", "AlreadyExists")
    gone = done(cc, cc.delete_resource(TypeName="AWS::SNS::Topic", Identifier="arn:aws:sns:us-east-1:000000000000:no"))
    assert (gone["OperationStatus"], gone["ErrorCode"]) == ("FAILED", "NotFound")
    url = first["Identifier"]
    for change, reason in [(("replace", "/QueueName", "other"), "NotUpdatable"),
                           (("replace", "/Arn", "x"), "NotUpdatable"),
                           (("remove", "/RedrivePolicy", None), "InvalidRequest"),
                           (("add", "/Nonsense", 1), "InvalidRequest")]:
        failed = done(cc, cc.update_resource(TypeName="AWS::SQS::Queue", Identifier=url, PatchDocument=patch(change)))
        assert (failed["OperationStatus"], failed["ErrorCode"]) == ("FAILED", reason), failed

    for kwargs in [{"TypeName": "AWS::EC2::VPC", "DesiredState": "{}"}]:
        with pytest.raises(ClientError) as e:
            cc.create_resource(**kwargs)
        assert code(e) == "UnsupportedActionException"
    with pytest.raises(ClientError) as e:
        cc.list_resources(TypeName="AWS::IAM::Policy")
    assert code(e) == "UnsupportedActionException"
    for bad in ["[]", "not json", json.dumps({"Unknown": 1})]:
        with pytest.raises(ClientError) as e:
            cc.create_resource(TypeName="AWS::SQS::Queue", DesiredState=bad)
        assert code(e) == "InvalidRequestException"

    failures = cc.list_resource_requests(ResourceRequestStatusFilter={"OperationStatuses": ["FAILED"]})
    assert {r["OperationStatus"] for r in failures["ResourceRequestStatusSummaries"]} == {"FAILED"}
    page = cc.list_resource_requests(MaxResults=1)
    assert len(page["ResourceRequestStatusSummaries"]) == 1 and page["NextToken"]

    with pytest.raises(ClientError) as e:
        cc.cancel_resource_request(RequestToken=first["RequestToken"])
    assert code(e) == "ConcurrentModificationException"
    with pytest.raises(ClientError) as e:
        cc.get_resource_request_status(RequestToken="nothing")
    assert code(e) == "RequestTokenNotFoundException"


@pytest.fixture(scope="module")
def enforced():
    yield from start({"MCLE_IAM": "enforce"})


def test_the_requester_needs_the_service_permissions(enforced):
    cc = client(enforced, "cloudcontrol", **user(enforced, ["cloudformation:*"], "*"))
    failed = done(cc, cc.create_resource(TypeName="AWS::SQS::Queue", DesiredState='{"QueueName": "cc-denied"}'))
    assert (failed["OperationStatus"], failed["ErrorCode"]) == ("FAILED", "AccessDenied")
    both = client(enforced, "cloudcontrol", **user(enforced, ["cloudformation:*", "sqs:*"], "*"))
    succeed(both, both.create_resource(TypeName="AWS::SQS::Queue", DesiredState='{"QueueName": "cc-allowed"}'))
    other = client(enforced, "cloudcontrol", **user(enforced, ["sqs:*"], "*"))
    assert not allowed(lambda: other.list_resources(TypeName="AWS::SQS::Queue"))
