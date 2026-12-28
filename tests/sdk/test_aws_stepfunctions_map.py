# verifies(L2): aws/sfn: ListMapRuns, DescribeMapRun, UpdateMapRun, RedriveExecution
import json
import time

import pytest

from conftest import start
from test_aws_stepfunctions import client, create, error_of, finished, history, output, run

DOUBLE = {"StartAt": "P", "States": {"P": {"Type": "Pass", "End": True}}}


def distributed(processor=DOUBLE, kind="STANDARD", **fields):
    p = {"ProcessorConfig": {"Mode": "DISTRIBUTED", "ExecutionType": kind}, **processor}
    return {"Type": "Map", "ItemProcessor": p, "End": True, **fields}


def bucket(sandbox, name, objects):
    s3 = client(sandbox, "s3")
    s3.create_bucket(Bucket=name)
    for key, body in objects.items():
        s3.put_object(Bucket=name, Key=key, Body=body)
    return s3


def read(resource, params, **config):
    return {"Resource": f"arn:aws:states:::s3:{resource}", "Parameters": params,
            **({"ReaderConfig": config} if config else {})}


def test_distributed_map_runs_children_and_describes_the_run(sandbox):
    sfn = client(sandbox, "stepfunctions")
    machine = create(sfn, "d", {"M": distributed(
        ItemsPath="$.items", MaxConcurrency=2, Label="work",
        ItemSelector={"n.$": "$$.Map.Item.Value", "i.$": "$$.Map.Item.Index", "tag.$": "$.tag"})})
    d = run(sfn, machine, {"items": [1, 2, 3], "tag": "t"})
    assert output(d) == [{"n": n, "i": n - 1, "tag": "t"} for n in (1, 2, 3)]
    arn = d["executionArn"]
    [listed] = sfn.list_map_runs(executionArn=arn)["mapRuns"]
    assert listed["mapRunArn"].startswith("arn:aws:states:us-east-1:000000000000:mapRun:d/work:")
    described = sfn.describe_map_run(mapRunArn=listed["mapRunArn"])
    assert (described["status"], described["maxConcurrency"]) == ("SUCCEEDED", 2)
    assert described["itemCounts"]["succeeded"] == described["itemCounts"]["total"] == 3
    children = sfn.list_executions(mapRunArn=listed["mapRunArn"])["executions"]
    assert len(children) == 3 and all(c["itemCount"] == 1 for c in children)
    child = sfn.describe_execution(executionArn=children[0]["executionArn"])
    assert child["mapRunArn"] == listed["mapRunArn"] and child["redriveStatus"] == "NOT_REDRIVABLE"
    assert [e["name"] for e in sfn.list_executions(stateMachineArn=machine)["executions"]] == [d["name"]]
    types = [e["type"] for e in history(sfn, arn)]
    assert types[2:-2] == ["MapStateStarted", "MapRunStarted", "MapRunSucceeded"]
    assert history(sfn, arn)[3]["mapRunStartedEventDetails"]["mapRunArn"] == listed["mapRunArn"]
    assert error_of(sfn.update_map_run, mapRunArn=listed["mapRunArn"], maxConcurrency=1) == "ValidationException"
    assert error_of(sfn.describe_map_run, mapRunArn=listed["mapRunArn"] + "x") == "ResourceNotFound"
    # An empty data set succeeds with no child.
    assert output(run(sfn, machine, {"items": [], "tag": ""})) == []


def test_item_readers_batcher_and_result_writer(sandbox):
    sfn = client(sandbox, "stepfunctions")
    s3 = bucket(sandbox, "data", {
        "in.json": json.dumps([1, 2, 3, 4, 5]),
        "in.jsonl": '{"a": 1}\n\n{"a": 2}\n',
        "in.csv": 'id;name\r\n1;"x;y"\r\n2;\r\n',
        "p/one": "1", "p/two": "22",
    })
    cases = [
        ("json", read("getObject", {"Bucket": "data", "Key": "in.json"}, InputType="JSON", MaxItems=3), [1, 2, 3]),
        ("jsonl", read("getObject", {"Bucket": "data", "Key.$": "$.key"}, InputType="JSONL"), [{"a": 1}, {"a": 2}]),
        ("csv", read("getObject", {"Bucket": "data", "Key": "in.csv"}, InputType="CSV",
                     CSVHeaderLocation="FIRST_ROW", CSVDelimiter="SEMICOLON"),
         [{"id": "1", "name": "x;y"}, {"id": "2", "name": ""}]),
        ("list", read("listObjectsV2", {"Bucket": "data", "Prefix": "p/"}), None),
    ]
    for name, reader, expected in cases:
        machine = create(sfn, name, {"M": distributed(ItemReader=reader, kind="EXPRESS")})
        got = output(run(sfn, machine, {"key": "in.jsonl"}))
        if expected is None:
            assert [(o["Key"], o["Size"]) for o in got] == [("p/one", 1), ("p/two", 2)]
        else:
            assert got == expected

    machine = create(sfn, "batch", {"M": distributed(
        ItemReader=read("getObject", {"Bucket": "data", "Key": "in.json"}, InputType="JSON"),
        ItemBatcher={"MaxItemsPerBatch": 2, "BatchInput": {"job.$": "$.job"}})})
    d = run(sfn, machine, {"job": "j"})
    assert output(d) == [{"Items": i, "BatchInput": {"job": "j"}} for i in ([1, 2], [3, 4], [5])]
    [listed] = sfn.list_map_runs(executionArn=d["executionArn"])["mapRuns"]
    described = sfn.describe_map_run(mapRunArn=listed["mapRunArn"])
    assert (described["itemCounts"]["total"], described["executionCounts"]["total"]) == (5, 3)

    machine = create(sfn, "write", {"M": distributed(
        ItemsPath="$", ResultWriter={"Resource": "arn:aws:states:::s3:putObject",
                                     "Parameters": {"Bucket": "data", "Prefix": "out"}})})
    result = output(run(sfn, machine, [7, 8]))
    key = result["ResultWriterDetails"]["Key"]
    assert key.startswith("out/") and key.endswith("/manifest.json")
    manifest = json.load(s3.get_object(Bucket="data", Key=key)["Body"])
    assert manifest["MapRunArn"] == result["MapRunArn"] and not manifest["ResultFiles"]["FAILED"]
    [file] = manifest["ResultFiles"]["SUCCEEDED"]
    rows = json.load(s3.get_object(Bucket="data", Key=file["Key"])["Body"])
    assert [json.loads(r["Output"]) for r in rows] == [7, 8]

    missing = create(sfn, "missing", {"M": distributed(
        ItemReader=read("getObject", {"Bucket": "data", "Key": "no"}, InputType="JSON"))})
    assert run(sfn, missing)["error"] == "States.ItemReaderFailed"


def test_tolerated_failures_and_redrive(sandbox):
    sfn = client(sandbox, "stepfunctions")
    check = {"StartAt": "C", "States": {
        "C": {"Type": "Choice", "Choices": [{"Variable": "$", "NumericEquals": 0, "Next": "F"}], "Default": "Ok"},
        "F": {"Type": "Fail", "Error": "Zero", "Cause": "zero"},
        "Ok": {"Type": "Succeed"}}}
    tolerant = create(sfn, "tolerant", {"M": distributed(check, ToleratedFailurePercentage=50)})
    assert output(run(sfn, tolerant, [1, 0, 2])) == [1, 2]
    d = run(sfn, tolerant, [0, 0, 1])
    assert d["error"] == "States.ExceedToleratedFailureThreshold"
    assert d["redriveStatus"] == "REDRIVABLE"

    s3 = bucket(sandbox, "flip", {"in.json": "[1]"})
    wait = {"StartAt": "G", "States": {"G": {"Type": "Task", "Resource": "arn:aws:states:::aws-sdk:s3:getObject",
                                             "Parameters": {"Bucket": "flip", "Key.$": "$"}, "End": True}}}
    machine = create(sfn, "redrive", {"M": distributed(wait, ItemsPath="$")})
    d = run(sfn, machine, ["in.json", "later"])
    assert d["status"] == "FAILED", d
    s3.put_object(Bucket="flip", Key="later", Body="now")
    arn = d["executionArn"]
    assert sfn.redrive_execution(executionArn=arn)["redriveDate"]
    d = finished(sfn, arn)
    assert [o["Body"] for o in output(d)] == ["[1]", "now"]
    assert d["redriveCount"] == 1 and d["redriveStatus"] == "NOT_REDRIVABLE"
    [listed] = sfn.list_map_runs(executionArn=arn)["mapRuns"]
    assert sfn.describe_map_run(mapRunArn=listed["mapRunArn"])["redriveCount"] == 1
    assert "ExecutionRedriven" in [e["type"] for e in history(sfn, arn)]
    assert error_of(sfn.redrive_execution, executionArn=arn) == "ExecutionNotRedrivable"


def test_stopping_the_parent_aborts_the_run(sandbox):
    sfn = client(sandbox, "stepfunctions")
    wait = {"StartAt": "W", "States": {"W": {"Type": "Wait", "Seconds": 600, "End": True}}}
    machine = create(sfn, "stop", {"M": distributed(wait, MaxConcurrency=1)})
    arn = sfn.start_execution(stateMachineArn=machine, input="[1, 2]")["executionArn"]
    deadline = time.time() + 10
    while not sfn.list_map_runs(executionArn=arn)["mapRuns"]:
        assert time.time() < deadline
        time.sleep(0.02)
    [listed] = sfn.list_map_runs(executionArn=arn)["mapRuns"]
    sfn.update_map_run(mapRunArn=listed["mapRunArn"], maxConcurrency=2)
    while sfn.describe_map_run(mapRunArn=listed["mapRunArn"])["executionCounts"]["running"] != 2:
        assert time.time() < deadline
        time.sleep(0.02)
    sfn.stop_execution(executionArn=arn)
    described = sfn.describe_map_run(mapRunArn=listed["mapRunArn"])
    assert described["status"] == "ABORTED" and described["executionCounts"]["aborted"] == 2


def test_jsonata_distributed_map(sandbox):
    sfn = client(sandbox, "stepfunctions")
    child = {"StartAt": "P", "States": {"P": {"Type": "Pass", "Output": "{% $states.input * 2 %}", "End": True}}}
    machine = create(sfn, "jx", {"M": distributed(
        child, Items="{% $states.input.list %}", ItemSelector="{% $states.context.Map.Item.Value + 1 %}",
        ToleratedFailureCount=0)}, QueryLanguage="JSONata")
    assert output(run(sfn, machine, {"list": [1, 2]})) == [4, 6]


@pytest.fixture
def enforcing():
    yield from start({"MCLE_IAM": "enforce"})


def test_map_runs_are_authorized(enforcing):
    import boto3

    def anonymous(name, key="test", secret="test"):
        return boto3.client(name, endpoint_url=enforcing, region_name="us-east-1",
                            aws_access_key_id=key, aws_secret_access_key=secret)

    iam = anonymous("iam")
    iam.create_user(UserName="u")
    key = iam.create_access_key(UserName="u")["AccessKey"]
    sfn = anonymous("stepfunctions", key["AccessKeyId"], key["SecretAccessKey"])
    arn = "arn:aws:states:us-east-1:000000000000:execution:m:n"
    assert error_of(sfn.list_map_runs, executionArn=arn) == "AccessDeniedException"
    assert error_of(sfn.redrive_execution, executionArn=arn) == "AccessDeniedException"
    iam.put_user_policy(UserName="u", PolicyName="p", PolicyDocument=json.dumps({
        "Version": "2012-10-17", "Statement": [{
            "Effect": "Allow", "Action": ["states:ListMapRuns", "states:RedriveExecution"], "Resource": "*"}]}))
    assert error_of(sfn.list_map_runs, executionArn=arn) == "ExecutionDoesNotExist"
    assert error_of(sfn.redrive_execution, executionArn=arn) == "ExecutionDoesNotExist"
    assert error_of(sfn.describe_map_run, mapRunArn=arn.replace("execution", "mapRun")) == "AccessDeniedException"
