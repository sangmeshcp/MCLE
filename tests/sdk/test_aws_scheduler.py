# verifies(L2): aws/scheduler: CreateSchedule, GetSchedule, UpdateSchedule, DeleteSchedule, ListSchedules
# verifies(L2): aws/scheduler: CreateScheduleGroup, GetScheduleGroup, DeleteScheduleGroup, ListScheduleGroups
# verifies(L2): aws/scheduler: TagResource, UntagResource, ListTagsForResource
import contextlib
import json
import time
import urllib.request

import boto3
import pytest
from botocore.config import Config
from botocore.exceptions import ClientError

from conftest import start

started = contextlib.contextmanager(start)
FIXED = {"MCLE_CLOCK": "fixed:2030-01-01T00:00:00Z"}

ROLE = "arn:aws:iam::000000000000:role/scheduler"
OFF = {"Mode": "OFF"}


def client(sandbox, name):
    url, sb = sandbox
    return boto3.client(name, endpoint_url=url, region_name="us-east-1", aws_access_key_id=sb["access_key"],
                        aws_secret_access_key="x", config=Config(retries={"max_attempts": 1}))


@pytest.fixture
def frozen():
    """A server whose clock only moves when told to, so schedules fire exactly when a test says."""
    yield from start(FIXED)


@pytest.fixture
def server(frozen):
    return frozen, {"access_key": "test"}


def advance(url, seconds):
    req = urllib.request.Request(f"{url}/_mcle/clock/advance", method="POST",
                                 data=json.dumps({"ms": int(seconds * 1000)}).encode())
    urllib.request.urlopen(req)


def queue(sqs, name):
    url = sqs.create_queue(QueueName=name)["QueueUrl"]
    arn = sqs.get_queue_attributes(QueueUrl=url, AttributeNames=["QueueArn"])["Attributes"]["QueueArn"]
    return url, arn


def receive(sqs, url, count, seconds=15):
    out = []
    deadline = time.time() + seconds
    while len(out) < count:
        for m in sqs.receive_message(QueueUrl=url, MaxNumberOfMessages=10, MessageAttributeNames=["All"],
                                     MessageSystemAttributeNames=["All"]).get("Messages", []):
            out.append(m)
            sqs.delete_message(QueueUrl=url, ReceiptHandle=m["ReceiptHandle"])
        assert time.time() < deadline, f"{len(out)} of {count} messages"
        time.sleep(0.05)
    return out


def nothing(sqs, url):
    time.sleep(0.5)
    return not sqs.receive_message(QueueUrl=url).get("Messages")


def error_of(call, **kwargs):
    with pytest.raises(ClientError) as e:
        call(**kwargs)
    return e.value.response["Error"]["Code"]


def make(scheduler, name, expression, target, **extra):
    return scheduler.create_schedule(Name=name, ScheduleExpression=expression,
                                     FlexibleTimeWindow=OFF, Target=target, **extra)["ScheduleArn"]


def test_schedules_and_groups(server):
    scheduler, sqs = client(server, "scheduler"), client(server, "sqs")
    _, arn = queue(sqs, "q")
    target = {"Arn": arn, "RoleArn": ROLE}

    group = scheduler.create_schedule_group(Name="jobs", Tags=[{"Key": "team", "Value": "a"}])["ScheduleGroupArn"]
    assert group == "arn:aws:scheduler:us-east-1:000000000000:schedule-group/jobs"
    assert error_of(scheduler.create_schedule_group, Name="jobs") == "ConflictException"
    assert scheduler.get_schedule_group(Name="jobs")["State"] == "ACTIVE"
    names = [g["Name"] for g in scheduler.list_schedule_groups()["ScheduleGroups"]]
    assert names == ["default", "jobs"]

    scheduler.tag_resource(ResourceArn=group, Tags=[{"Key": "env", "Value": "test"}])
    scheduler.untag_resource(ResourceArn=group, TagKeys=["team"])
    assert scheduler.list_tags_for_resource(ResourceArn=group)["Tags"] == [{"Key": "env", "Value": "test"}]

    created = make(scheduler, "nightly", "cron(0 2 * * ? *)", target, GroupName="jobs", Description="d")
    assert created == "arn:aws:scheduler:us-east-1:000000000000:schedule/jobs/nightly"
    make(scheduler, "hourly", "rate(1 hour)", target, State="DISABLED")
    got = scheduler.get_schedule(Name="nightly", GroupName="jobs")
    assert (got["Arn"], got["State"], got["Description"], got["ScheduleExpressionTimezone"]) == (
        created, "ENABLED", "d", "UTC")
    assert got["Target"] == target and got["FlexibleTimeWindow"] == OFF
    assert error_of(scheduler.get_schedule, Name="nightly") == "ResourceNotFoundException"
    assert error_of(make, scheduler=scheduler, name="hourly", expression="rate(1 hour)",
                    target=target) == "ConflictException"

    # An update replaces the schedule: what it omits goes back to the default.
    scheduler.update_schedule(Name="nightly", GroupName="jobs", ScheduleExpression="rate(1 day)",
                              FlexibleTimeWindow={"Mode": "FLEXIBLE", "MaximumWindowInMinutes": 5}, Target=target)
    got = scheduler.get_schedule(Name="nightly", GroupName="jobs")
    assert got["ScheduleExpression"] == "rate(1 day)" and "Description" not in got

    assert [s["Name"] for s in scheduler.list_schedules()["Schedules"]] == ["hourly", "nightly"]
    assert [s["Name"] for s in scheduler.list_schedules(GroupName="jobs")["Schedules"]] == ["nightly"]
    assert [s["Name"] for s in scheduler.list_schedules(State="DISABLED")["Schedules"]] == ["hourly"]
    first = scheduler.list_schedules(MaxResults=1)
    rest = scheduler.list_schedules(MaxResults=1, NextToken=first["NextToken"])
    assert rest["Schedules"][0]["Name"] == "nightly" and "NextToken" not in rest

    scheduler.delete_schedule(Name="hourly")
    assert error_of(scheduler.delete_schedule, Name="hourly") == "ResourceNotFoundException"
    scheduler.delete_schedule_group(Name="jobs")
    assert scheduler.list_schedules()["Schedules"] == []
    assert error_of(scheduler.delete_schedule_group, Name="default") == "ValidationException"


def test_what_is_refused(server):
    scheduler, sqs = client(server, "scheduler"), client(server, "sqs")
    _, arn = queue(sqs, "q")
    good = {"Arn": arn, "RoleArn": ROLE}

    def code(expression="rate(1 minute)", target=good, **extra):
        return error_of(make, scheduler=scheduler, name="s", expression=expression, target=target, **extra)

    assert code("rate(0 minutes)") == "ValidationException"
    assert code("cron(* * * * * *)") == "ValidationException"
    assert code(ScheduleExpressionTimezone="Europe/Paris") == "ValidationException"
    assert code(KmsKeyArn="arn:aws:kms:us-east-1:000000000000:key/" + "a" * 36) == "ValidationException"
    assert code(target={**good, "EcsParameters": {"TaskDefinitionArn": "x"}}) == "ValidationException"
    assert code(target={**good, "KinesisParameters": {"PartitionKey": "p"}}) == "ValidationException"
    assert code(target={"Arn": "arn:aws:codebuild:us-east-1:000000000000:project/p",
                        "RoleArn": ROLE}) == "ValidationException"
    universal = "arn:aws:scheduler:::aws-sdk:sqs:getQueueUrl"
    assert code(target={"Arn": universal, "RoleArn": ROLE, "Input": "{}"}) == "ValidationException"
    assert code(target={**good, "RetryPolicy": {"MaximumRetryAttempts": 1000}}) != "ConflictException"
    assert code(target={**good, "Input": "[" * 30000 + "]" * 30000, "Arn":
                        "arn:aws:scheduler:::aws-sdk:sqs:sendMessage"}) == "ValidationException"
    assert code("cron(" + "1," * 30000 + " * * * ? *)") == "ValidationException"
    assert scheduler.list_schedules()["Schedules"] == []


def test_rate_and_cron_fire_on_the_clock(server, frozen):
    scheduler, sqs = client(server, "scheduler"), client(server, "sqs")
    url, arn = queue(sqs, "ticks")
    body = "<aws.scheduler.schedule-arn> <aws.scheduler.scheduled-time> <aws.scheduler.attempt-number>"
    every = make(scheduler, "every", "rate(5 minutes)", {"Arn": arn, "RoleArn": ROLE, "Input": body})

    [first] = receive(sqs, url, 1)
    assert first["Body"] == f"{every} 2030-01-01T00:00:00Z 1"
    assert nothing(sqs, url)
    advance(frozen, 10 * 60)
    assert sorted(m["Body"].split()[1] for m in receive(sqs, url, 2)) == [
        "2030-01-01T00:05:00Z", "2030-01-01T00:10:00Z"]
    scheduler.delete_schedule(Name="every")

    # 2030-01-01 is a Tuesday, ten minutes past midnight by now.
    make(scheduler, "weekday", "cron(30 1 ? * WED *)", {"Arn": arn, "RoleArn": ROLE, "Input": "wed"},
         StartDate=1893456000)
    advance(frozen, 24 * 3600)
    assert nothing(sqs, url)
    advance(frozen, 2 * 3600)
    assert [m["Body"] for m in receive(sqs, url, 1)] == ["wed"]


def test_one_time_schedule_deletes_itself(server, frozen):
    scheduler, sqs = client(server, "scheduler"), client(server, "sqs")
    url, arn = queue(sqs, "once")
    make(scheduler, "once", "at(2030-01-01T01:00:00)", {"Arn": arn, "RoleArn": ROLE, "Input": "now"},
         ActionAfterCompletion="DELETE")
    assert nothing(sqs, url)
    advance(frozen, 3600)
    assert receive(sqs, url, 1)[0]["Body"] == "now"
    deadline = time.time() + 10
    while scheduler.list_schedules()["Schedules"]:
        assert time.time() < deadline
        time.sleep(0.05)


def test_retries_then_dead_letter_queue(server, frozen):
    scheduler, sqs = client(server, "scheduler"), client(server, "sqs")
    dlq_url, dlq = queue(sqs, "dlq")
    missing = "arn:aws:sqs:us-east-1:000000000000:nowhere"
    make(scheduler, "lost", "at(2030-01-01T00:00:00)", {
        "Arn": missing, "RoleArn": ROLE, "Input": "payload",
        "RetryPolicy": {"MaximumRetryAttempts": 2}, "DeadLetterConfig": {"Arn": dlq}})
    assert nothing(sqs, dlq_url)
    for _ in range(3):
        advance(frozen, 60)
        time.sleep(0.5)
    [dead] = receive(sqs, dlq_url, 1)
    assert dead["Body"] == "payload"
    attributes = dead["MessageAttributes"]
    assert attributes["TARGET_ARN"]["StringValue"] == missing
    assert "QueueDoesNotExist" in attributes["ERROR_CODE"]["StringValue"]


def test_templated_and_universal_targets(server):
    scheduler, sqs = client(server, "scheduler"), client(server, "sqs")
    sns, events = client(server, "sns"), client(server, "events")
    url, arn = queue(sqs, "out")

    topic = sns.create_topic(Name="t")["TopicArn"]
    sns.subscribe(TopicArn=topic, Protocol="sqs", Endpoint=arn)
    make(scheduler, "to-sns", "at(2030-01-01T00:00:00)", {"Arn": topic, "RoleArn": ROLE, "Input": "via-sns"})
    assert json.loads(receive(sqs, url, 1)[0]["Body"])["Message"] == "via-sns"

    events.put_rule(Name="r", EventPattern=json.dumps({"source": ["my.app"]}))
    events.put_targets(Rule="r", Targets=[{"Id": "1", "Arn": arn}])
    bus = "arn:aws:events:us-east-1:000000000000:event-bus/default"
    make(scheduler, "to-bus", "at(2030-01-01T00:00:00)", {
        "Arn": bus, "RoleArn": ROLE, "Input": '{"n": 1}',
        "EventBridgeParameters": {"Source": "my.app", "DetailType": "tick"}})
    event = json.loads(receive(sqs, url, 1)[0]["Body"])
    assert (event["detail-type"], event["detail"]) == ("tick", {"n": 1})

    make(scheduler, "universal", "at(2030-01-01T00:00:00)", {
        "Arn": "arn:aws:scheduler:::aws-sdk:sqs:sendMessage", "RoleArn": ROLE,
        "Input": json.dumps({"QueueUrl": url, "MessageBody": "universal"})})
    assert receive(sqs, url, 1)[0]["Body"] == "universal"


def test_runs_as_the_role_under_enforce():
    with started({**FIXED, "MCLE_IAM": "enforce"}) as url:
        admin = (url, {"access_key": "test"})
        iam, sqs, scheduler = (client(admin, n) for n in ("iam", "sqs", "scheduler"))
        out_url, out = queue(sqs, "allowed")
        dead_url, dead = queue(sqs, "dead")
        _, other = queue(sqs, "other")
        trust = {"Version": "2012-10-17", "Statement": [{
            "Effect": "Allow", "Principal": {"Service": "scheduler.amazonaws.com"}, "Action": "sts:AssumeRole"}]}
        role = iam.create_role(RoleName="s", AssumeRolePolicyDocument=json.dumps(trust))["Role"]["Arn"]
        iam.put_role_policy(RoleName="s", PolicyName="p", PolicyDocument=json.dumps({
            "Version": "2012-10-17",
            "Statement": [{"Effect": "Allow", "Action": "sqs:SendMessage", "Resource": [out, dead]}]}))
        base = {"RoleArn": role, "RetryPolicy": {"MaximumRetryAttempts": 0}, "DeadLetterConfig": {"Arn": dead}}
        make(scheduler, "yes", "at(2030-01-01T00:00:00)", {**base, "Arn": out, "Input": "yes"})
        assert receive(sqs, out_url, 1)[0]["Body"] == "yes"
        make(scheduler, "no", "at(2030-01-01T00:00:00)", {**base, "Arn": other, "Input": "no"})
        [refused] = receive(sqs, dead_url, 1)
        assert refused["MessageAttributes"]["ERROR_CODE"]["StringValue"] == "AccessDeniedException"

        # A role that does not trust Scheduler cannot be handed to it.
        trust["Statement"][0]["Principal"]["Service"] = "lambda.amazonaws.com"
        wrong = iam.create_role(RoleName="w", AssumeRolePolicyDocument=json.dumps(trust))["Role"]["Arn"]
        assert error_of(make, scheduler=scheduler, name="w", expression="rate(1 hour)",
                        target={"Arn": out, "RoleArn": wrong}) == "ValidationException"


def test_permissions_on_the_schedule_and_the_role():
    with started({"MCLE_IAM": "enforce"}) as url:
        admin = (url, {"access_key": "test"})
        iam, sqs = client(admin, "iam"), client(admin, "sqs")
        _, arn = queue(sqs, "q")
        iam.create_user(UserName="u")
        key = iam.create_access_key(UserName="u")["AccessKey"]
        base = "arn:aws:scheduler:us-east-1:000000000000:schedule/default/"

        def allow(*statements):
            iam.put_user_policy(UserName="u", PolicyName="p", PolicyDocument=json.dumps(
                {"Version": "2012-10-17", "Statement": list(statements)}))

        user = boto3.client("scheduler", endpoint_url=url, region_name="us-east-1",
                            aws_access_key_id=key["AccessKeyId"], aws_secret_access_key=key["SecretAccessKey"])
        schedules = {"Effect": "Allow", "Action": "scheduler:*", "Resource": base + "app-*"}
        role = "arn:aws:iam::000000000000:role/r"
        passing = {"Effect": "Allow", "Action": "iam:PassRole", "Resource": role,
                   "Condition": {"StringEquals": {"iam:PassedToService": "scheduler.amazonaws.com"}}}
        target = {"Arn": arn, "RoleArn": role}

        allow(schedules)
        with pytest.raises(ClientError) as e:
            make(user, "app-1", "rate(1 hour)", target)
        assert "iam:PassRole" in e.value.response["Error"]["Message"]
        allow(schedules, passing)
        make(user, "app-1", "rate(1 hour)", target)
        assert user.get_schedule(Name="app-1")["Name"] == "app-1"
        # A sibling outside the pattern.
        assert error_of(make, scheduler=user, name="web-1", expression="rate(1 hour)",
                        target=target) == "AccessDeniedException"
        allow(schedules, passing, {"Effect": "Deny", "Action": "scheduler:DeleteSchedule", "Resource": "*"})
        assert error_of(user.delete_schedule, Name="app-1") == "AccessDeniedException"
