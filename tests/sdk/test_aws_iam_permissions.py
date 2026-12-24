# verifies(L2): aws/s3: CopyObject, UploadPartCopy, PutBucketReplication
# verifies(L2): aws/dynamodb: BatchGetItem, BatchWriteItem, TransactWriteItems
# verifies(L2): aws/events: PutTargets
# verifies(L2): aws/ec2: RunInstances, CreateLaunchTemplate
"""Requests that need several permissions are checked for each of them: roles nested in a
request, the tables of a batch and the source of a copy (RFC 0018)."""
import json
import urllib.request

import pytest
from botocore.exceptions import ClientError

from test_aws_iam_passrole import ROLE, passing
from test_aws_iam_resources import ACCOUNT, allowed, arn, client, url, user  # noqa: F401

GOOD, BAD = ROLE + "given", ROLE + "other"


def check_pass(url, service, action, call, passed_to, good=GOOD, bad=BAD):
    """`call(client, role)` hands `role` over: allowed, sibling denied, explicit deny."""

    def run(statements, role):
        creds = user(url, action, "*", extra=statements)
        return allowed(lambda: call(client(url, service, **creds), role))

    assert not run([], good), "passed a role without iam:PassRole"
    assert run([passing(good, passed_to)], good)
    assert not run([passing(good, passed_to)], bad), "passed another role"
    assert not run([passing(good, "other.amazonaws.com")], good), "passed to another service"
    deny = {"Effect": "Deny", "Action": "iam:PassRole", "Resource": good}
    assert not run([passing("*", passed_to), deny], good)


def test_ecs_task_overrides(url):
    for method in ["run_task", "start_task"]:
        for field in ["taskRoleArn", "executionRoleArn"]:
            def call(ecs, role):
                extra = {"containerInstances": ["i"]} if method == "start_task" else {}
                getattr(ecs, method)(taskDefinition="t:1", overrides={field: role}, **extra)

            action = "ecs:RunTask" if method == "run_task" else "ecs:StartTask"
            check_pass(url, "ecs", action, call, "ecs-tasks.amazonaws.com")


def test_event_targets_each_role(url):
    def call(events, role):
        events.put_targets(Rule="r", Targets=[
            {"Id": "a", "Arn": arn("sqs", "q")},
            {"Id": "b", "Arn": arn("ecs", "cluster/c"), "RoleArn": role},
        ])

    check_pass(url, "events", "events:PutTargets", call, "events.amazonaws.com")
    # One refused role among several refuses the request.
    creds = user(url, "events:PutTargets", "*", extra=[passing(GOOD, "events.amazonaws.com")])
    events = client(url, "events", **creds)
    targets = [{"Id": i, "Arn": arn("sqs", "q"), "RoleArn": r} for i, r in [("a", GOOD), ("b", BAD)]]
    with pytest.raises(ClientError) as e:
        events.put_targets(Rule="r", Targets=targets)
    assert BAD in e.value.response["Error"]["Message"]


def test_explain_lists_every_check_and_the_log_shows_the_resource(url):
    creds = user(url, "events:PutTargets", "*", extra=[passing(GOOD, "events.amazonaws.com")])
    with pytest.raises(ClientError) as e:
        client(url, "events", **creds).put_targets(
            Rule="explained", Targets=[{"Id": "a", "Arn": arn("sqs", "q"), "RoleArn": BAD}])
    request_id = e.value.response["ResponseMetadata"]["RequestId"]
    with urllib.request.urlopen(f"{url}/_mcle/iam/explain?request_id={request_id}") as r:
        explained = json.load(r)
    assert explained["request"]["action"] == "iam:PassRole"
    assert explained["request"]["resource"] == BAD
    assert [c["request"]["action"] for c in explained["also"]] == ["events:PutTargets"]
    assert explained["also"][0]["request"]["resource"] == "explained"


def test_other_nested_roles(url):
    cases = [
        ("appconfig", "appconfig:CreateEnvironment", "appconfig.amazonaws.com",
         lambda c, r: c.create_environment(ApplicationId="a", Name="n", Monitors=[{"AlarmArn": "x", "AlarmRoleArn": r}])),
        ("autoscaling", "autoscaling:CreateAutoScalingGroup", "autoscaling.amazonaws.com",
         lambda c, r: c.create_auto_scaling_group(
             AutoScalingGroupName="g", MinSize=0, MaxSize=1, AvailabilityZones=["us-east-1a"],
             LifecycleHookSpecificationList=[{"LifecycleHookName": "h", "LifecycleTransition": "autoscaling:EC2_INSTANCE_LAUNCHING",
                                              "RoleARN": r}])),
        ("eks", "eks:CreateAddon", "pods.eks.amazonaws.com",
         lambda c, r: c.create_addon(clusterName="c", addonName="vpc-cni",
                                     podIdentityAssociations=[{"serviceAccount": "s", "roleArn": r}])),
        ("s3", "s3:PutReplicationConfiguration", "s3.amazonaws.com",
         lambda c, r: c.put_bucket_replication(Bucket="nobucket", ReplicationConfiguration={
             "Role": r, "Rules": [{"Status": "Enabled", "Destination": {"Bucket": "arn:aws:s3:::d"}, "Prefix": ""}]})),
        ("sns", "sns:CreateTopic", "sns.amazonaws.com",
         lambda c, r: c.create_topic(Name="t", Attributes={"SQSSuccessFeedbackRoleArn": r})),
    ]
    for service, action, passed_to, call in cases:
        check_pass(url, service, action, call, passed_to)


def profile(url, name, role):
    iam = client(url, "iam")
    iam.create_role(RoleName=role, AssumeRolePolicyDocument="{}")
    created = iam.create_instance_profile(InstanceProfileName=name)["InstanceProfile"]
    iam.add_role_to_instance_profile(InstanceProfileName=name, RoleName=role)
    return created["Arn"]


@pytest.mark.parametrize("by", ["Arn", "Name"])
def test_an_instance_profile_passes_its_role(url, by):
    admin = client(url, "iam")
    good_role, bad_role = f"ec2-given-{by}", f"ec2-other-{by}"
    arns = {"given": profile(url, f"given-{by}", good_role), "other": profile(url, f"other-{by}", bad_role)}
    admin.create_instance_profile(InstanceProfileName=f"empty-{by}")

    def value(which):
        return arns.get(which, f"arn:aws:iam::{ACCOUNT}:instance-profile/{which}-{by}") if by == "Arn" else f"{which}-{by}"

    def call(ec2, which):
        ec2.run_instances(ImageId="ami-1", MinCount=1, MaxCount=1, IamInstanceProfile={by: value(which)})

    def run(statements, which):
        creds = user(url, "ec2:RunInstances", "*", extra=statements)
        return allowed(lambda: call(client(url, "ec2", **creds), which))

    role = ROLE + good_role
    grant = passing(role, "ec2.amazonaws.com")
    assert not run([], "given")
    assert run([grant], "given")
    assert not run([grant], "other"), "passed the role of another profile"
    assert not run([grant], "absent") and not run([grant], "empty"), "a profile that may hold any role"
    assert not run([passing("*", "ec2.amazonaws.com"), {"Effect": "Deny", "Action": "iam:PassRole", "Resource": role}], "given")
    # Without a profile there is nothing to pass.
    creds = user(url, "ec2:RunInstances", "*")
    assert allowed(lambda: client(url, "ec2", **creds).run_instances(ImageId="ami-1", MinCount=1, MaxCount=1))

    def template(ec2, which):
        ec2.create_launch_template(LaunchTemplateName=f"{which}-{by}-{len(which)}",
                                   LaunchTemplateData={"IamInstanceProfile": {by: value(which)}})

    creds = user(url, "ec2:CreateLaunchTemplate", "*", extra=[grant])
    assert allowed(lambda: template(client(url, "ec2", **creds), "given"))
    assert not allowed(lambda: template(client(url, "ec2", **creds), "other"))


def table(admin, name):
    admin.create_table(TableName=name, KeySchema=[{"AttributeName": "k", "KeyType": "HASH"}],
                       AttributeDefinitions=[{"AttributeName": "k", "AttributeType": "S"}],
                       BillingMode="PAY_PER_REQUEST")


def test_batches_and_transactions_are_judged_per_table(url):
    admin = client(url, "dynamodb")
    for name in ["batch-mine", "batch-other"]:
        table(admin, name)
    mine, other = arn("dynamodb", "table/batch-mine"), arn("dynamodb", "table/batch-other")
    put = {"PutRequest": {"Item": {"k": {"S": "1"}}}}
    get = {"Keys": [{"k": {"S": "1"}}]}
    operations = [
        ("dynamodb:BatchWriteItem", lambda ddb, names: ddb.batch_write_item(RequestItems={n: [put] for n in names})),
        ("dynamodb:BatchGetItem", lambda ddb, names: ddb.batch_get_item(RequestItems={n: get for n in names})),
        (["dynamodb:PutItem", "dynamodb:UpdateItem", "dynamodb:DeleteItem"],
         lambda ddb, names: ddb.transact_write_items(
             TransactItems=[{"Put": {"TableName": n, "Item": {"k": {"S": "1"}}}} for n in names])),
        ("dynamodb:GetItem", lambda ddb, names: ddb.transact_get_items(
            TransactItems=[{"Get": {"TableName": n, "Key": {"k": {"S": "1"}}}} for n in names])),
    ]
    for action, call in operations:
        def run(resources, names, extra=()):
            ddb = client(url, "dynamodb", **user(url, action, resources, extra=extra))
            return allowed(lambda: call(ddb, names))

        assert run(mine, ["batch-mine"]), action
        assert run(mine, [mine]), "by ARN"
        assert not run(mine, ["batch-other"]), action
        assert not run(mine, ["batch-mine", "batch-other"]), action
        assert run([mine, other], ["batch-mine", "batch-other"]), action
        deny = {"Effect": "Deny", "Action": "dynamodb:*", "Resource": other}
        assert not run("*", ["batch-mine", "batch-other"], [deny]), action
    # An ARN with more behind the table's name would slip past a deny on that table.
    ddb = client(url, "dynamodb", **user(url, "dynamodb:BatchGetItem", "*",
                                         extra=[{"Effect": "Deny", "Action": "dynamodb:*", "Resource": other}]))
    with pytest.raises(ClientError) as e:
        ddb.batch_get_item(RequestItems={other + "/x": get})
    assert "Responses" not in e.value.response
    many = {f"t{n}": get for n in range(201)}
    with pytest.raises(ClientError) as e:
        client(url, "dynamodb", **user(url, "dynamodb:*", "*")).batch_get_item(RequestItems=many)
    assert e.value.response["Error"]["Code"] == "AccessDeniedException"


def test_copy_needs_read_access_to_the_source(url):
    admin = client(url, "s3")
    for bucket in ["copy-src", "copy-dst"]:
        admin.create_bucket(Bucket=bucket)
    for key in ["public/a b?", "secret/x", "public/x|*y"]:
        admin.put_object(Bucket="copy-src", Key=key, Body=b"data")
    write = {"Effect": "Allow", "Action": "s3:PutObject", "Resource": "arn:aws:s3:::copy-dst/*"}

    def run(key, extra=(), part=False):
        creds = user(url, "s3:GetObject", "arn:aws:s3:::copy-src/public/*", extra=[write, *extra])
        s3 = client(url, "s3", **creds)
        source = {"Bucket": "copy-src", "Key": key}
        if not part:
            return allowed(lambda: s3.copy_object(Bucket="copy-dst", Key="o", CopySource=source))
        upload = admin.create_multipart_upload(Bucket="copy-dst", Key="o")["UploadId"]
        return allowed(lambda: s3.upload_part_copy(Bucket="copy-dst", Key="o", UploadId=upload, PartNumber=1,
                                                   CopySource=source))

    deny = {"Effect": "Deny", "Action": "s3:GetObject", "Resource": "arn:aws:s3:::copy-src/public/*"}
    for part in [False, True]:
        assert run("public/a b?", part=part)
        assert not run("secret/x", part=part), "read a source without s3:GetObject on it"
        assert not run("public/a b?", [deny], part=part)
    assert run("public/x|*y")
    # The copy-source header makes any object write a copy, however the request was routed.
    creds = user(url, "s3:GetObject", "arn:aws:s3:::copy-src/public/*", extra=[write])
    s3 = client(url, "s3", **creds)
    assert allowed(lambda: s3.put_object(Bucket="copy-dst", Key="plain", Body=b"x"))

    def add_header(request, **_):
        request.headers["x-amz-copy-source"] = "copy-src/secret/x"

    s3.meta.events.register("before-sign.s3.PutObject", add_header)
    assert not allowed(lambda: s3.put_object(Bucket="copy-dst", Key="stolen", Body=b""))


def test_deeply_nested_values_do_not_stop_the_emulator(url):
    creds = user(url, "events:PutTargets", "*")
    body = '{"Rule":"r","Targets":' + "[" * 30000 + "]" * 30000 + "}"
    with pytest.raises(ClientError):
        client(url, "events", **creds).put_targets(Rule="r", Targets=[{"Id": "a", "Arn": "x", "RoleArn": GOOD}])
    for target in ["AWSEvents.PutTargets", "DynamoDB_20120810.TransactWriteItems"]:
        request = urllib.request.Request(url, data=body.encode(), headers={
            "Content-Type": "application/x-amz-json-1.1", "X-Amz-Target": target,
            "Authorization": "AWS4-HMAC-SHA256 Credential=test/20260101/us-east-1/events/aws4_request, "
                             "SignedHeaders=host, Signature=0"})
        with pytest.raises(urllib.error.HTTPError) as e:
            urllib.request.urlopen(request)
        assert e.value.code == 400
    assert client(url, "sts").get_caller_identity()
