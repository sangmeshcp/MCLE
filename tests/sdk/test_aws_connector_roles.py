# verifies(L2): aws/scheduler: CreateSchedule
# verifies(L2): aws/pipes: CreatePipe
# verifies(L2): aws/firehose: CreateDeliveryStream
# verifies(L2): aws/events: PutTargets
"""A service runs as the role its ARN ends in, so under enforce that exact role has to be the one the
caller may pass."""
import contextlib
import json
import time

import boto3
import pytest
from botocore.config import Config
from botocore.exceptions import ClientError

from conftest import start

started = contextlib.contextmanager(start)

ACCOUNT, OTHER = "000000000000", "111111111111"
SERVICES = ["scheduler.amazonaws.com", "pipes.amazonaws.com", "firehose.amazonaws.com", "events.amazonaws.com"]
TRUST = json.dumps({"Version": "2012-10-17", "Statement": [
    {"Effect": "Allow", "Action": "sts:AssumeRole", "Principal": {"Service": SERVICES}}]})


def client(url, name, key="test", secret="x"):
    return boto3.client(name, endpoint_url=url, region_name="us-east-1", aws_access_key_id=key,
                        aws_secret_access_key=secret,
                        config=Config(inject_host_prefix=False, parameter_validation=False,
                                      retries={"max_attempts": 1}))


def role(name, account=ACCOUNT):
    return f"arn:aws:iam::{account}:role/{name}"


def hand_overs(url, key, secret):
    """Every call that takes a role: (label, call with that role in one place and a good one elsewhere)."""
    c = lambda n: client(url, n, key, secret)
    scheduler, pipes, firehose, events = (c(n) for n in ["scheduler", "pipes", "firehose", "events"])
    queue = f"arn:aws:sqs:us-east-1:{ACCOUNT}:q"
    stream = f"arn:aws:kinesis:us-east-1:{ACCOUNT}:stream/k"
    good = role("ok")
    count = iter(range(10_000))
    name = lambda: f"n{next(count)}"

    def delivery(destination=good, source=good, transform=good):
        firehose.create_delivery_stream(
            DeliveryStreamName=name(), DeliveryStreamType="KinesisStreamAsSource",
            KinesisStreamSourceConfiguration={"KinesisStreamARN": stream, "RoleARN": source},
            ExtendedS3DestinationConfiguration={
                "RoleARN": destination, "BucketARN": "arn:aws:s3:::out",
                "ProcessingConfiguration": {"Enabled": True, "Processors": [{"Type": "Lambda", "Parameters": [
                    {"ParameterName": "LambdaArn",
                     "ParameterValue": f"arn:aws:lambda:us-east-1:{ACCOUNT}:function:f"},
                    {"ParameterName": "RoleArn", "ParameterValue": transform}]}]}})

    return [
        ("scheduler", lambda r: scheduler.create_schedule(
            Name=name(), ScheduleExpression="rate(1 day)", FlexibleTimeWindow={"Mode": "OFF"},
            Target={"Arn": queue, "RoleArn": r})),
        ("pipes", lambda r: pipes.create_pipe(Name=name(), Source=queue, Target=queue, RoleArn=r,
                                              DesiredState="STOPPED")),
        ("firehose destination", lambda r: delivery(destination=r)),
        ("firehose source", lambda r: delivery(source=r)),
        ("firehose transform", lambda r: delivery(transform=r)),
        ("events target", lambda r: refused_entry(events.put_targets(
            Rule="r", Targets=[{"Id": "1", "Arn": queue, "RoleArn": r}]))),
    ]


def refused_entry(out):
    assert out["FailedEntryCount"] == 0, out


def test_only_the_role_that_will_run_can_be_passed():
    with started({"MCLE_IAM": "enforce"}) as url:
        iam = client(url, "iam")
        iam.create_role(RoleName="ok", AssumeRolePolicyDocument=TRUST)
        client(url, "sqs").create_queue(QueueName="q")
        client(url, "kinesis").create_stream(StreamName="k", ShardCount=1)
        client(url, "s3").create_bucket(Bucket="out")
        client(url, "events").put_rule(Name="r", EventPattern='{"source":["x"]}')
        iam.create_user(UserName="u")
        key = iam.create_access_key(UserName="u")["AccessKey"]

        def allow(*resources):
            iam.put_user_policy(UserName="u", PolicyName="p", PolicyDocument=json.dumps({
                "Version": "2012-10-17", "Statement": [
                    {"Effect": "Allow", "Action": ["scheduler:CreateSchedule", "pipes:CreatePipe",
                                                   "firehose:CreateDeliveryStream", "events:PutTargets"],
                     "Resource": "*"},
                    {"Effect": "Allow", "Action": "iam:PassRole", "Resource": list(resources)}]}))

        calls = hand_overs(url, key["AccessKeyId"], key["SecretAccessKey"])
        passed = []

        def must_be_denied(sent, when):
            for label, call in calls:
                try:
                    call(sent)
                    passed.append((label, sent, when))
                except ClientError as e:
                    if not e.response["Error"]["Code"].startswith("AccessDenied"):
                        passed.append((label, sent, when, e.response["Error"]["Code"]))

        allow(role("ok*"))
        for label, call in calls:
            call(role("ok"))
        tricks = [role("ok/admin"), role("ok|*/admin"), role("ok */admin"), role("admin")]
        must_be_denied(role("admin"), "before the role admin exists")
        iam.create_role(RoleName="admin", AssumeRolePolicyDocument=TRUST)
        for sent in tricks + [role("admin", OTHER), role("ok/admin", OTHER)]:
            must_be_denied(sent, "with the role admin")
        # A role of another account can be passed by no one.
        allow(role("ok*"), role("ok*", OTHER))
        must_be_denied(role("ok", OTHER), "of another account")
        assert passed == [], "\n".join(str(p) for p in passed)


def test_a_role_made_later_at_another_path_is_not_the_one_passed():
    with started({"MCLE_IAM": "enforce"}) as url:
        iam, sqs, pipes = client(url, "iam"), client(url, "sqs"), client(url, "pipes")
        everything = json.dumps({"Version": "2012-10-17", "Statement": [
            {"Effect": "Allow", "Action": "*", "Resource": "*"}]})
        queues = {}
        for path in ("team", "other"):
            for end in ("in", "out"):
                queues[path, end] = sqs.create_queue(QueueName=f"{path}-{end}")["QueueUrl"]
            arn = f"arn:aws:sqs:us-east-1:{ACCOUNT}:{path}"
            pipes.create_pipe(Name=path, Source=f"{arn}-in", Target=f"{arn}-out",
                              RoleArn=role(f"team/{path}-role"))
            iam.create_role(RoleName=f"{path}-role", Path=f"/{path}/", AssumeRolePolicyDocument=TRUST)
            iam.put_role_policy(RoleName=f"{path}-role", PolicyName="p", PolicyDocument=everything)
            sqs.send_message(QueueUrl=queues[path, "in"], MessageBody=path)
        received = lambda path: sqs.receive_message(
            QueueUrl=queues[path, "out"], WaitTimeSeconds=10 if path == "team" else 2).get("Messages", [])
        assert [m["Body"] for m in received("team")], "the role that was passed delivers"
        time.sleep(1)
        assert received("other") == []
