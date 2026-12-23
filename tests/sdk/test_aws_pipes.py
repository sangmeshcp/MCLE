# verifies(L2): aws/pipes: CreatePipe, DescribePipe, UpdatePipe, DeletePipe, ListPipes
# verifies(L2): aws/pipes: StartPipe, StopPipe, TagResource, UntagResource, ListTagsForResource
import base64
import contextlib
import io
import json
import time
import urllib.request
import zipfile

import boto3
import pytest
from botocore.config import Config
from botocore.exceptions import ClientError

from conftest import start

started = contextlib.contextmanager(start)
ROLE = "arn:aws:iam::000000000000:role/pipes"

CODE = """
import json, os

def handler(event, context):
    if os.environ.get("MODE") == "enrich":
        return [{"n": json.loads(r["body"])["n"] * 10} for r in event]
    if os.environ.get("MODE") == "partial":
        return {"batchItemFailures": [{"itemIdentifier": r["messageId"]} for r in event if r["body"] == "bad"]}
    if os.environ.get("MODE") == "fail":
        raise RuntimeError("no")
    return event
"""


def client(sandbox, name):
    url, sb = sandbox
    return boto3.client(name, endpoint_url=url, region_name="us-east-1", aws_access_key_id=sb["access_key"],
                        aws_secret_access_key="x",
                        config=Config(inject_host_prefix=False, retries={"max_attempts": 1}))


def function(sandbox, name, mode="echo"):
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w") as z:
        z.writestr("app.py", CODE)
    lam = client(sandbox, "lambda")
    return lam.create_function(FunctionName=name, Runtime="python3.12", Role=ROLE, Handler="app.handler",
                               Code={"ZipFile": buf.getvalue()}, Environment={"Variables": {"MODE": mode}})["FunctionArn"]


def queue(sqs, name, **attributes):
    url = sqs.create_queue(QueueName=name, Attributes=attributes)["QueueUrl"]
    arn = sqs.get_queue_attributes(QueueUrl=url, AttributeNames=["QueueArn"])["Attributes"]["QueueArn"]
    return url, arn


def receive(sqs, url, count, seconds=20):
    out = []
    deadline = time.time() + seconds
    while len(out) < count:
        for m in sqs.receive_message(QueueUrl=url, MaxNumberOfMessages=10).get("Messages", []):
            out.append(m["Body"])
            sqs.delete_message(QueueUrl=url, ReceiptHandle=m["ReceiptHandle"])
        assert time.time() < deadline, out
        time.sleep(0.05)
    return out


def left(sqs, url):
    a = sqs.get_queue_attributes(QueueUrl=url, AttributeNames=["All"])["Attributes"]
    return int(a["ApproximateNumberOfMessages"]) + int(a["ApproximateNumberOfMessagesNotVisible"])


def eventually(what, seconds=20):
    deadline = time.time() + seconds
    while True:
        value = what()
        if value:
            return value
        assert time.time() < deadline
        time.sleep(0.05)


def error_of(call, **kwargs):
    with pytest.raises(ClientError) as e:
        call(**kwargs)
    return e.value.response["Error"]["Code"]


def test_pipe_lifecycle_and_tags(sandbox):
    pipes, sqs = client(sandbox, "pipes"), client(sandbox, "sqs")
    _, source = queue(sqs, "in")
    out_url, target = queue(sqs, "out")
    arn = "arn:aws:pipes:us-east-1:000000000000:pipe/p"

    made = pipes.create_pipe(Name="p", Source=source, Target=target, RoleArn=ROLE, Tags={"team": "a"},
                             DesiredState="STOPPED", Description="d")
    assert (made["Arn"], made["CurrentState"]) == (arn, "STOPPED")
    assert error_of(pipes.create_pipe, Name="p", Source=source, Target=target, RoleArn=ROLE) == "ConflictException"
    sqs.send_message(QueueUrl=sqs.get_queue_url(QueueName="in")["QueueUrl"], MessageBody="one")
    time.sleep(0.5)
    assert left(sqs, out_url) == 0

    got = pipes.describe_pipe(Name="p")
    assert (got["Source"], got["Target"], got["RoleArn"], got["Description"]) == (source, target, ROLE, "d")
    assert pipes.start_pipe(Name="p")["DesiredState"] == "RUNNING"
    assert json.loads(receive(sqs, out_url, 1)[0])["body"] == "one"
    assert pipes.stop_pipe(Name="p")["CurrentState"] == "STOPPED"

    pipes.update_pipe(Name="p", RoleArn=ROLE, TargetParameters={"InputTemplate": '{"got": <$.body>}'},
                      DesiredState="RUNNING")
    assert pipes.describe_pipe(Name="p")["Description"] == "d"
    sqs.send_message(QueueUrl=sqs.get_queue_url(QueueName="in")["QueueUrl"], MessageBody='{"k": 1}')
    assert json.loads(receive(sqs, out_url, 1)[0]) == {"got": {"k": 1}}

    pipes.tag_resource(resourceArn=arn, tags={"env": "test"})
    pipes.untag_resource(resourceArn=arn, tagKeys=["team"])
    assert pipes.list_tags_for_resource(resourceArn=arn)["tags"] == {"env": "test"}
    assert [p["Name"] for p in pipes.list_pipes(NamePrefix="p")["Pipes"]] == ["p"]
    assert pipes.list_pipes(CurrentState="STOPPED")["Pipes"] == []

    assert pipes.delete_pipe(Name="p")["CurrentState"] == "DELETING"
    assert error_of(pipes.describe_pipe, Name="p") == "NotFoundException"


def test_what_is_refused(sandbox):
    pipes, sqs = client(sandbox, "pipes"), client(sandbox, "sqs")
    _, source = queue(sqs, "in")
    _, target = queue(sqs, "out")

    def code(**changes):
        args = {"Name": "p", "Source": source, "Target": target, "RoleArn": ROLE, **changes}
        return error_of(pipes.create_pipe, **args)

    assert code(Source="arn:aws:mq:us-east-1:000000000000:broker:b") == "ValidationException"
    assert code(Source=source + "-missing") == "ValidationException"
    assert code(Target="arn:aws:ecs:us-east-1:000000000000:cluster/c") == "ValidationException"
    assert code(Enrichment=target) == "ValidationException"
    assert code(SourceParameters={"SqsQueueParameters": {"BatchSize": 20000}}) != "ConflictException"
    assert code(SourceParameters={"FilterCriteria": {"Filters": [{"Pattern": "[" * 3000}]}}) == "ValidationException"
    assert code(LogConfiguration={"Level": "ERROR"}) == "ValidationException"
    assert code(TargetParameters={"HttpParameters": {}}) == "ValidationException"
    assert code(TargetParameters={"KinesisStreamParameters": {"PartitionKey": "k"}}) == "ValidationException"
    assert pipes.list_pipes()["Pipes"] == []


def test_filter_enrichment_and_partial_failures(sandbox):
    pipes, sqs = client(sandbox, "pipes"), client(sandbox, "sqs")
    url, source = queue(sqs, "in")
    out_url, target = queue(sqs, "out")
    pipes.create_pipe(
        Name="p", Source=source, Target=target, RoleArn=ROLE, Enrichment=function(sandbox, "enrich", "enrich"),
        SourceParameters={"FilterCriteria": {"Filters": [{"Pattern": json.dumps({"body": {"keep": [True]}})}]}})
    for n, keep in [(1, True), (2, False), (3, True)]:
        sqs.send_message(QueueUrl=url, MessageBody=json.dumps({"n": n, "keep": keep}))
    assert sorted(json.loads(b)["n"] for b in receive(sqs, out_url, 2)) == [10, 30]
    eventually(lambda: left(sqs, url) == 0)

    bad_url, bad = queue(sqs, "partial", VisibilityTimeout="600")
    pipes.create_pipe(Name="q", Source=bad, Target=function(sandbox, "partial", "partial"), RoleArn=ROLE,
                      SourceParameters={"SqsQueueParameters": {"BatchSize": 2, "MaximumBatchingWindowInSeconds": 1}})
    sqs.send_message(QueueUrl=bad_url, MessageBody="good")
    sqs.send_message(QueueUrl=bad_url, MessageBody="bad")
    eventually(lambda: left(sqs, bad_url) == 1)
    time.sleep(0.5)
    assert left(sqs, bad_url) == 1
    assert eventually(lambda: pipes.describe_pipe(Name="q").get("StateReason"))


def test_dynamodb_stream_to_state_machine(sandbox):
    pipes, sqs = client(sandbox, "pipes"), client(sandbox, "sqs")
    ddb, sfn = client(sandbox, "dynamodb"), client(sandbox, "stepfunctions")
    table = ddb.create_table(
        TableName="t", KeySchema=[{"AttributeName": "id", "KeyType": "HASH"}],
        AttributeDefinitions=[{"AttributeName": "id", "AttributeType": "S"}], BillingMode="PAY_PER_REQUEST",
        StreamSpecification={"StreamEnabled": True, "StreamViewType": "NEW_IMAGE"})["TableDescription"]
    ddb.put_item(TableName="t", Item={"id": {"S": "before"}})
    machine = sfn.create_state_machine(name="m", roleArn="arn:aws:iam::000000000000:role/states", definition=json.dumps(
        {"StartAt": "Done", "States": {"Done": {"Type": "Succeed"}}}))["stateMachineArn"]
    pipes.create_pipe(
        Name="p", Source=table["LatestStreamArn"], Target=machine, RoleArn=ROLE,
        SourceParameters={"DynamoDBStreamParameters": {"StartingPosition": "LATEST"},
                          "FilterCriteria": {"Filters": [{"Pattern": '{"eventName": ["INSERT"]}'}]}},
        TargetParameters={"StepFunctionStateMachineParameters": {"InvocationType": "FIRE_AND_FORGET"}})
    ddb.put_item(TableName="t", Item={"id": {"S": "after"}})
    [execution] = eventually(lambda: sfn.list_executions(stateMachineArn=machine)["executions"])
    records = json.loads(sfn.describe_execution(executionArn=execution["executionArn"])["input"])
    assert [r["dynamodb"]["Keys"]["id"]["S"] for r in records] == ["after"]


def test_kinesis_source_dead_letters_and_moves_on(sandbox):
    pipes, sqs, kinesis = client(sandbox, "pipes"), client(sandbox, "sqs"), client(sandbox, "kinesis")
    dlq_url, dlq = queue(sqs, "dlq")
    kinesis.create_stream(StreamName="s", ShardCount=1)
    stream = kinesis.describe_stream(StreamName="s")["StreamDescription"]["StreamARN"]
    kinesis.put_record(StreamName="s", PartitionKey="k", Data=b'{"n": 1}')
    missing = "arn:aws:sqs:us-east-1:000000000000:nowhere"
    pipes.create_pipe(Name="p", Source=stream, Target=missing, RoleArn=ROLE, SourceParameters={
        "KinesisStreamParameters": {"StartingPosition": "TRIM_HORIZON", "MaximumRetryAttempts": 0,
                                    "DeadLetterConfig": {"Arn": dlq}}})
    info = json.loads(receive(sqs, dlq_url, 1)[0])
    assert info["KinesisBatchInfo"]["batchSize"] == 1 and info["context"]["partnerResourceArn"].endswith("pipe/p")

    out_url, out = queue(sqs, "out")
    pipes.update_pipe(Name="p", RoleArn=ROLE, Target=out,
                      TargetParameters={"InputTemplate": '{"n": <$.data.n>, "key": "<$.partitionKey>"}'})
    kinesis.put_record(StreamName="s", PartitionKey="k2", Data=b'{"n": 2}')
    assert json.loads(receive(sqs, out_url, 1)[0]) == {"n": 2, "key": "k2"}


def test_batches_reach_streams_buses_and_logs(sandbox):
    pipes, sqs, kinesis = client(sandbox, "pipes"), client(sandbox, "sqs"), client(sandbox, "kinesis")
    logs, events = client(sandbox, "logs"), client(sandbox, "events")
    kinesis.create_stream(StreamName="dst", ShardCount=1)
    logs.create_log_group(logGroupName="/g")
    logs.create_log_stream(logGroupName="/g", logStreamName="s")
    out_url, out = queue(sqs, "out")
    events.put_rule(Name="r", EventPattern=json.dumps({"source": ["Pipe to-bus"]}))
    events.put_targets(Rule="r", Targets=[{"Id": "1", "Arn": out}])
    targets = {
        "to-stream": ("arn:aws:kinesis:us-east-1:000000000000:stream/dst",
                      {"KinesisStreamParameters": {"PartitionKey": "$.body"}}),
        "to-logs": ("arn:aws:logs:us-east-1:000000000000:log-group:/g:*",
                    {"CloudWatchLogsParameters": {"LogStreamName": "s"}, "InputTemplate": '"<$.body>"'}),
        "to-bus": ("arn:aws:events:us-east-1:000000000000:event-bus/default", {}),
    }
    for name, (target, parameters) in targets.items():
        url, source = queue(sqs, name)
        pipes.create_pipe(Name=name, Source=source, Target=target, RoleArn=ROLE, TargetParameters=parameters)
        sqs.send_message(QueueUrl=url, MessageBody="hello")
    it = kinesis.get_shard_iterator(StreamName="dst", ShardId="shardId-000000000000",
                                    ShardIteratorType="TRIM_HORIZON")["ShardIterator"]
    [record] = eventually(lambda: kinesis.get_records(ShardIterator=it)["Records"])
    assert record["PartitionKey"] == "hello"
    [line] = eventually(lambda: logs.get_log_events(logGroupName="/g", logStreamName="s")["events"])
    assert line["message"] == '"hello"'
    assert json.loads(receive(sqs, out_url, 1)[0])["detail-type"] == "Event from aws:sqs"


def test_a_pipe_into_its_own_source_stays_bounded(sandbox):
    pipes, sqs = client(sandbox, "pipes"), client(sandbox, "sqs")
    url, source = queue(sqs, "loop")
    pipes.create_pipe(Name="p", Source=source, Target=source, RoleArn=ROLE,
                      TargetParameters={"InputTemplate": '"again"'})
    sqs.send_message(QueueUrl=url, MessageBody="start")
    time.sleep(2)
    assert left(sqs, url) == 1
    pipes.delete_pipe(Name="p")


def test_runs_as_the_role_and_needs_permission_under_enforce():
    with started({"MCLE_IAM": "enforce"}) as url:
        admin = (url, {"access_key": "test"})
        iam, sqs, pipes = (client(admin, n) for n in ("iam", "sqs", "pipes"))
        in_url, source = queue(sqs, "in")
        out_url, out = queue(sqs, "out")
        _, other = queue(sqs, "other")
        trust = {"Version": "2012-10-17", "Statement": [{
            "Effect": "Allow", "Principal": {"Service": "pipes.amazonaws.com"}, "Action": "sts:AssumeRole"}]}
        role = iam.create_role(RoleName="p", AssumeRolePolicyDocument=json.dumps(trust))["Role"]["Arn"]
        iam.put_role_policy(RoleName="p", PolicyName="p", PolicyDocument=json.dumps({
            "Version": "2012-10-17", "Statement": [
                {"Effect": "Allow", "Action": ["sqs:ReceiveMessage", "sqs:DeleteMessage"], "Resource": source},
                {"Effect": "Allow", "Action": "sqs:SendMessage", "Resource": out}]}))
        iam.create_user(UserName="u")
        key = iam.create_access_key(UserName="u")["AccessKey"]
        user = boto3.client("pipes", endpoint_url=url, region_name="us-east-1",
                            aws_access_key_id=key["AccessKeyId"], aws_secret_access_key=key["SecretAccessKey"])
        base = "arn:aws:pipes:us-east-1:000000000000:pipe/"
        own = {"Effect": "Allow", "Action": "pipes:*", "Resource": base + "app-*"}
        passing = {"Effect": "Allow", "Action": "iam:PassRole", "Resource": role,
                   "Condition": {"StringEquals": {"iam:PassedToService": "pipes.amazonaws.com"}}}

        def allow(*statements):
            iam.put_user_policy(UserName="u", PolicyName="p", PolicyDocument=json.dumps(
                {"Version": "2012-10-17", "Statement": list(statements)}))

        allow(own)
        with pytest.raises(ClientError) as e:
            user.create_pipe(Name="app-1", Source=source, Target=out, RoleArn=role)
        assert "iam:PassRole" in e.value.response["Error"]["Message"]
        allow(own, passing)
        assert error_of(user.create_pipe, Name="web-1", Source=source, Target=out,
                        RoleArn=role) == "AccessDeniedException"
        user.create_pipe(Name="app-1", Source=source, Target=out, RoleArn=role)
        sqs.send_message(QueueUrl=in_url, MessageBody="as the role")
        assert json.loads(receive(sqs, out_url, 1)[0])["body"] == "as the role"

        # The role may not write to the other queue: the message stays and the pipe says why.
        user.update_pipe(Name="app-1", RoleArn=role, Target=other)
        sqs.send_message(QueueUrl=in_url, MessageBody="refused")
        reason = eventually(lambda: user.describe_pipe(Name="app-1").get("StateReason"))
        assert "sqs:SendMessage" in reason
        assert left(sqs, in_url) == 1
        allow(own, passing, {"Effect": "Deny", "Action": "pipes:DeletePipe", "Resource": "*"})
        assert error_of(user.delete_pipe, Name="app-1") == "AccessDeniedException"
