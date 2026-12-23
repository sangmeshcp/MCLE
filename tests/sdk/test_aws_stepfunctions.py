# verifies(L2): aws/sfn: CreateStateMachine, DescribeStateMachine, UpdateStateMachine, DeleteStateMachine, ListStateMachines
# verifies(L2): aws/sfn: DescribeStateMachineForExecution, ValidateStateMachineDefinition
# verifies(L2): aws/sfn: PublishStateMachineVersion, ListStateMachineVersions, DeleteStateMachineVersion
# verifies(L2): aws/sfn: CreateActivity, DeleteActivity, DescribeActivity, ListActivities, GetActivityTask
# verifies(L2): aws/sfn: StartExecution, StartSyncExecution, StopExecution, DescribeExecution, ListExecutions, GetExecutionHistory
# verifies(L2): aws/sfn: SendTaskSuccess, SendTaskFailure, SendTaskHeartbeat, TagResource, UntagResource, ListTagsForResource
import io
import json
import time
import urllib.request
import uuid
import zipfile

import boto3
import pytest
from botocore.config import Config
from botocore.exceptions import ClientError

from conftest import start

ROLE = "arn:aws:iam::000000000000:role/states"


def client(sandbox, name):
    url, sb = sandbox
    # Without this, StartSyncExecution goes to the host `sync-localhost`.
    return boto3.client(name, endpoint_url=url, region_name="us-east-1", aws_access_key_id=sb["access_key"],
                        aws_secret_access_key="x",
                        config=Config(inject_host_prefix=False, retries={"max_attempts": 1}))


def create(sfn, name, states, kind="STANDARD", start_at=None, role=ROLE, **extra):
    definition = {"StartAt": start_at or next(iter(states)), "States": states, **extra}
    return sfn.create_state_machine(name=name, definition=json.dumps(definition), roleArn=role,
                                    type=kind)["stateMachineArn"]


def finished(sfn, arn, seconds=20):
    deadline = time.time() + seconds
    while True:
        d = sfn.describe_execution(executionArn=arn)
        if d["status"] != "RUNNING":
            return d
        assert time.time() < deadline, sfn.get_execution_history(executionArn=arn)["events"][-3:]
        time.sleep(0.02)


def run(sfn, machine, payload=None):
    arn = sfn.start_execution(stateMachineArn=machine, input=json.dumps(payload or {}))["executionArn"]
    return finished(sfn, arn)


def output(d):
    assert d["status"] == "SUCCEEDED", d
    return json.loads(d["output"])


def error_of(call, **kwargs):
    with pytest.raises(ClientError) as e:
        call(**kwargs)
    return e.value.response["Error"]["Code"]


def history(sfn, arn, **kwargs):
    return sfn.get_execution_history(executionArn=arn, **kwargs)["events"]


def advance(url, seconds):
    req = urllib.request.Request(f"{url}/_mcle/clock/advance", method="POST",
                                 data=json.dumps({"ms": int(seconds * 1000)}).encode())
    urllib.request.urlopen(req)


def test_machines_versions_and_tags(sandbox):
    sfn = client(sandbox, "stepfunctions")
    states = {"Done": {"Type": "Succeed"}}
    arn = create(sfn, "m", states)
    assert arn == "arn:aws:states:us-east-1:000000000000:stateMachine:m"
    assert create(sfn, "m", states) == arn
    assert error_of(sfn.create_state_machine, name="m", roleArn=ROLE, definition=json.dumps(
        {"StartAt": "X", "States": {"X": {"Type": "Succeed"}}})) == "StateMachineAlreadyExists"
    d = sfn.describe_state_machine(stateMachineArn=arn)
    assert d["status"] == "ACTIVE" and d["type"] == "STANDARD" and d["roleArn"] == ROLE
    assert d["loggingConfiguration"]["level"] == "OFF"
    assert [m["name"] for m in sfn.list_state_machines()["stateMachines"]] == ["m"]

    updated = sfn.update_state_machine(stateMachineArn=arn, roleArn=ROLE + "2", publish=True)
    assert updated["stateMachineVersionArn"] == arn + ":1"
    assert sfn.publish_state_machine_version(stateMachineArn=arn)["stateMachineVersionArn"] == arn + ":1"
    assert [v["stateMachineVersionArn"] for v in
            sfn.list_state_machine_versions(stateMachineArn=arn)["stateMachineVersions"]] == [arn + ":1"]
    assert sfn.describe_state_machine(stateMachineArn=arn + ":1")["roleArn"] == ROLE + "2"
    sfn.delete_state_machine_version(stateMachineVersionArn=arn + ":1")

    sfn.tag_resource(resourceArn=arn, tags=[{"key": "a", "value": "1"}, {"key": "b", "value": "2"}])
    sfn.untag_resource(resourceArn=arn, tagKeys=["a"])
    assert sfn.list_tags_for_resource(resourceArn=arn)["tags"] == [{"key": "b", "value": "2"}]

    assert error_of(sfn.create_state_machine, name="a b", roleArn=ROLE, definition="{}") == "InvalidName"
    sfn.delete_state_machine(stateMachineArn=arn)
    assert error_of(sfn.describe_state_machine, stateMachineArn=arn) == "StateMachineDoesNotExist"


BAD = [
    ("not json", "INVALID_JSON_DESCRIPTION"),
    ({"States": {}}, "MISSING_TRANSITION_TARGET"),
    ({"StartAt": "A", "States": {"A": {"Type": "Pass"}}}, "Next"),
    ({"StartAt": "A", "States": {"A": {"Type": "Pass", "Next": "B"}}}, "not a state"),
    ({"StartAt": "A", "States": {"A": {"Type": "Succeed"}, "B": {"Type": "Succeed"}}}, "not reachable"),
    ({"QueryLanguage": "JSONata", "StartAt": "A", "States": {"A": {"Type": "Succeed"}}}, "JSONata"),
    ({"StartAt": "A", "States": {"A": {"Type": "Succeed", "QueryLanguage": "JSONata"}}}, "JSONata"),
    ({"StartAt": "A", "States": {"A": {"Type": "Task", "End": True,
                                       "Resource": "arn:aws:states:::glue:startJobRun"}}}, "no integration"),
    ({"StartAt": "A", "States": {"A": {"Type": "Task", "End": True,
                                       "Resource": "arn:aws:states:::aws-sdk:ec2:runInstances"}}}, "no integration"),
    ({"StartAt": "A", "States": {"A": {"Type": "Map", "End": True, "ItemProcessor": {
        "ProcessorConfig": {"Mode": "DISTRIBUTED"}, "StartAt": "B", "States": {"B": {"Type": "Succeed"}}}}}},
     "distributed"),
    ({"StartAt": "A", "States": {"A": {"Type": "Pass", "End": True, "Parameters": {"x.$": "States.Nope()"}}}},
     "intrinsic"),
]


@pytest.mark.parametrize("definition,reason", BAD, ids=[str(i) for i in range(len(BAD))])
def test_invalid_definitions(sandbox, definition, reason):
    sfn = client(sandbox, "stepfunctions")
    text = definition if isinstance(definition, str) else json.dumps(definition)
    with pytest.raises(ClientError) as e:
        sfn.create_state_machine(name="bad", definition=text, roleArn=ROLE)
    assert e.value.response["Error"]["Code"] == "InvalidDefinition"
    assert reason in e.value.response["Error"]["Message"]
    checked = sfn.validate_state_machine_definition(definition=text)
    assert checked["result"] == "FAIL" and checked["diagnostics"]
    assert sfn.list_state_machines()["stateMachines"] == []


def test_data_flow_choice_and_history(sandbox):
    sfn = client(sandbox, "stepfunctions")
    machine = create(sfn, "flow", {
        "Shape": {"Type": "Pass", "InputPath": "$.order", "ResultPath": "$.shaped", "OutputPath": "$",
                  "Parameters": {"id.$": "$.id", "label.$": "States.Format('order-{}', $.id)",
                                 "total.$": "States.MathAdd($.price, 1)", "who.$": "$$.Execution.Name",
                                 "list.$": "States.ArrayPartition($.items, 2)",
                                 "hash.$": "States.Hash($.id, 'SHA-256')", "nested": {"first.$": "$.items[0]"}},
                  "Next": "Route"},
        "Route": {"Type": "Choice", "Choices": [
            {"And": [{"Variable": "$.shaped.total", "NumericGreaterThan": 10},
                     {"Variable": "$.shaped.id", "StringMatches": "a*"}], "Next": "Big"},
            {"Variable": "$.shaped.missing", "IsPresent": True, "Next": "Big"}], "Default": "Small"},
        "Big": {"Type": "Pass", "Result": "big", "ResultPath": "$.size", "End": True},
        "Small": {"Type": "Pass", "Result": "small", "ResultPath": "$.size", "End": True},
    })
    arn = sfn.start_execution(stateMachineArn=machine, name="one", input=json.dumps(
        {"order": {"id": "a1", "price": 20, "items": [1, 2, 3]}}))["executionArn"]
    out = output(finished(sfn, arn))
    assert out["size"] == "big" and out["order"]["id"] == "a1"
    shaped = out["shaped"]
    assert shaped["label"] == "order-a1" and shaped["total"] == 21 and shaped["who"] == "one"
    assert shaped["list"] == [[1, 2], [3]] and shaped["nested"] == {"first": 1} and len(shaped["hash"]) == 64

    events = history(sfn, arn)
    assert [e["type"] for e in events] == [
        "ExecutionStarted", "PassStateEntered", "PassStateExited", "ChoiceStateEntered", "ChoiceStateExited",
        "PassStateEntered", "PassStateExited", "ExecutionSucceeded"]
    assert [e["id"] for e in events] == list(range(1, 9))
    assert [e["previousEventId"] for e in events] == list(range(0, 8))
    assert events[1]["stateEnteredEventDetails"]["name"] == "Shape"
    assert history(sfn, arn, reverseOrder=True)[0]["type"] == "ExecutionSucceeded"
    page = sfn.get_execution_history(executionArn=arn, maxResults=3)
    assert len(page["events"]) == 3 and len(history(sfn, arn, maxResults=3, nextToken=page["nextToken"])) == 3
    assert "input" not in history(sfn, arn, includeExecutionData=False)[0]["executionStartedEventDetails"]

    assert sfn.describe_state_machine_for_execution(executionArn=arn)["stateMachineArn"] == machine
    listed = sfn.list_executions(stateMachineArn=machine, statusFilter="SUCCEEDED")["executions"]
    assert [x["name"] for x in listed] == ["one"]
    assert error_of(sfn.start_execution, stateMachineArn=machine, name="one") == "ExecutionAlreadyExists"
    assert error_of(sfn.start_execution, stateMachineArn=machine, input="{") == "InvalidExecutionInput"
    assert error_of(sfn.describe_execution, executionArn=arn + "x") == "ExecutionDoesNotExist"


def test_errors_and_variables(sandbox):
    sfn = client(sandbox, "stepfunctions")
    machine = create(sfn, "errs", {"A": {"Type": "Pass", "Parameters": {"x.$": "$.nope"}, "End": True}})
    d = run(sfn, machine)
    assert d["status"] == "FAILED" and d["error"] == "States.Runtime" and "$.nope" in d["cause"]

    machine = create(sfn, "choice", {"C": {"Type": "Choice", "Choices": [
        {"Variable": "$.n", "NumericEquals": 1, "Next": "D"}]}, "D": {"Type": "Succeed"}})
    assert run(sfn, machine, {"n": 2})["error"] == "States.NoChoiceMatched"

    machine = create(sfn, "fail", {"F": {"Type": "Fail", "ErrorPath": "$.e", "Cause": "why"}})
    d = run(sfn, machine, {"e": "Custom"})
    assert (d["status"], d["error"], d["cause"]) == ("FAILED", "Custom", "why")

    machine = create(sfn, "vars", {
        "Set": {"Type": "Pass", "Assign": {"count.$": "$.start", "tag": "t"}, "Next": "Add"},
        "Add": {"Type": "Pass", "Assign": {"count.$": "States.MathAdd($count, 1)"}, "Next": "Check"},
        "Check": {"Type": "Choice", "Choices": [{"Variable": "$count", "NumericLessThan": 5, "Next": "Add"}],
                  "Default": "Out"},
        "Out": {"Type": "Pass", "Parameters": {"count.$": "$count", "tag.$": "$tag"}, "End": True},
    })
    assert output(run(sfn, machine, {"start": 1})) == {"count": 5, "tag": "t"}


def test_loop_is_bounded(sandbox):
    sfn = client(sandbox, "stepfunctions")
    machine = create(sfn, "loop", {"A": {"Type": "Pass", "Next": "B"}, "B": {"Type": "Pass", "Next": "A"}})
    d = finished(sfn, sfn.start_execution(stateMachineArn=machine)["executionArn"], 60)
    assert d["status"] == "FAILED" and d["error"] == "States.Runtime" and "25000" in d["cause"]
    page = sfn.get_execution_history(executionArn=d["executionArn"], reverseOrder=True, maxResults=1)
    assert 25000 <= page["events"][0]["id"] <= 25010


def test_parallel_and_map(sandbox):
    sfn = client(sandbox, "stepfunctions")
    machine = create(sfn, "par", {
        "P": {"Type": "Parallel", "ResultPath": "$.p", "Next": "M", "Branches": [
            {"StartAt": "L", "States": {"L": {"Type": "Pass", "Result": "l", "End": True}}},
            {"StartAt": "W", "States": {"W": {"Type": "Wait", "Seconds": 0, "Next": "R"},
                                        "R": {"Type": "Pass", "Result": "r", "End": True}}}]},
        "M": {"Type": "Map", "ItemsPath": "$.items", "MaxConcurrency": 2, "ResultPath": "$.m", "End": True,
              "ItemSelector": {"v.$": "$$.Map.Item.Value", "i.$": "$$.Map.Item.Index", "k.$": "$.k"},
              "ItemProcessor": {"StartAt": "I", "States": {"I": {"Type": "Pass", "End": True}}}},
    })
    arn = sfn.start_execution(stateMachineArn=machine, input=json.dumps(
        {"items": ["a", "b", "c"], "k": 9}))["executionArn"]
    out = output(finished(sfn, arn))
    assert out["p"] == ["l", "r"]
    assert out["m"] == [{"v": "a", "i": 0, "k": 9}, {"v": "b", "i": 1, "k": 9}, {"v": "c", "i": 2, "k": 9}]
    types = [e["type"] for e in history(sfn, arn)]
    for expected in ["ParallelStateEntered", "ParallelStateStarted", "ParallelStateSucceeded",
                     "ParallelStateExited", "MapStateStarted", "MapIterationStarted",
                     "MapIterationSucceeded", "MapStateSucceeded", "MapStateExited"]:
        assert expected in types
    assert output(run(sfn, machine, {"items": [], "k": 1}))["m"] == []

    failing = create(sfn, "parfail", {
        "P": {"Type": "Parallel", "End": True, "Catch": [
            {"ErrorEquals": ["Boom"], "ResultPath": "$.err", "Next": "Saved"}], "Branches": [
            {"StartAt": "F", "States": {"F": {"Type": "Fail", "Error": "Boom", "Cause": "c"}}},
            {"StartAt": "W", "States": {"W": {"Type": "Wait", "Seconds": 3600, "End": True}}}]},
        "Saved": {"Type": "Succeed"}})
    assert output(run(sfn, failing, {"a": 1})) == {"a": 1, "err": {"Error": "Boom", "Cause": "c"}}


PY = """
def handler(event, context):
    if event.get("fail"):
        raise KeyError("nope")
    return {"got": event.get("x"), "token": event.get("token")}
"""


def function(sandbox, name="work"):
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w") as z:
        z.writestr("app.py", PY)
    lam = client(sandbox, "lambda")
    return lam.create_function(FunctionName=name, Runtime="python3.12", Role=ROLE, Handler="app.handler",
                               Code={"ZipFile": buf.getvalue()})["FunctionArn"]


def test_lambda_tasks_retry_and_catch(sandbox):
    sfn = client(sandbox, "stepfunctions")
    fn = function(sandbox)
    machine = create(sfn, "lam", {
        "Direct": {"Type": "Task", "Resource": fn, "ResultPath": "$.direct", "Next": "Optimized"},
        "Optimized": {"Type": "Task", "Resource": "arn:aws:states:::lambda:invoke",
                      "Parameters": {"FunctionName": "work", "Payload": {"x.$": "$.x"}},
                      "ResultSelector": {"got.$": "$.Payload.got", "code.$": "$.StatusCode"},
                      "ResultPath": "$.optimized", "End": True},
    })
    arn = sfn.start_execution(stateMachineArn=machine, input='{"x": 7}')["executionArn"]
    out = output(finished(sfn, arn))
    assert out["direct"]["got"] == 7 and out["optimized"] == {"got": 7, "code": 200}
    types = [e["type"] for e in history(sfn, arn)]
    assert "LambdaFunctionScheduled" in types and "LambdaFunctionSucceeded" in types
    scheduled = next(e for e in history(sfn, arn) if e["type"] == "TaskScheduled")["taskScheduledEventDetails"]
    assert (scheduled["resourceType"], scheduled["resource"]) == ("lambda", "invoke")

    machine = create(sfn, "retry", {
        "T": {"Type": "Task", "Resource": fn, "End": True,
              "Retry": [{"ErrorEquals": ["KeyError"], "IntervalSeconds": 0, "MaxAttempts": 2}],
              "Catch": [{"ErrorEquals": ["States.TaskFailed"], "Next": "C"}]},
        "C": {"Type": "Succeed"}})
    arn = sfn.start_execution(stateMachineArn=machine, input='{"fail": true}')["executionArn"]
    out = output(finished(sfn, arn))
    assert out["Error"] == "KeyError" and json.loads(out["Cause"])["errorType"] == "KeyError"
    types = [e["type"] for e in history(sfn, arn)]
    assert types.count("LambdaFunctionScheduled") == 3 and types.count("LambdaFunctionFailed") == 3
    assert types.count("TaskStateEntered") == 1

    machine = create(sfn, "missing", {"T": {"Type": "Task", "End": True, "Resource":
                                            "arn:aws:lambda:us-east-1:000000000000:function:absent"}})
    assert run(sfn, machine)["error"] == "Lambda.ResourceNotFoundException"


def test_callback_through_sqs(sandbox):
    sfn, sqs = client(sandbox, "stepfunctions"), client(sandbox, "sqs")
    queue = sqs.create_queue(QueueName="approvals")["QueueUrl"]
    machine = create(sfn, "approve", {"Ask": {
        "Type": "Task", "Resource": "arn:aws:states:::sqs:sendMessage.waitForTaskToken", "End": True,
        "HeartbeatSeconds": 600, "ResultPath": "$.answer",
        "Parameters": {"QueueUrl": queue, "MessageBody": {"token.$": "$$.Task.Token", "order.$": "$.order"}}}})

    def ask(order):
        arn = sfn.start_execution(stateMachineArn=machine, input=json.dumps({"order": order}))["executionArn"]
        m = sqs.receive_message(QueueUrl=queue, WaitTimeSeconds=5)["Messages"][0]
        sqs.delete_message(QueueUrl=queue, ReceiptHandle=m["ReceiptHandle"])
        body = json.loads(m["Body"])
        assert body["order"] == order
        return arn, body["token"]

    arn, token = ask(1)
    assert sfn.describe_execution(executionArn=arn)["status"] == "RUNNING"
    sfn.send_task_heartbeat(taskToken=token)
    sfn.send_task_success(taskToken=token, output='{"ok": true}')
    assert output(finished(sfn, arn)) == {"order": 1, "answer": {"ok": True}}
    assert error_of(sfn.send_task_success, taskToken=token, output="{}") == "TaskTimedOut"
    assert error_of(sfn.send_task_success, taskToken="nonsense", output="{}") == "InvalidToken"
    types = [e["type"] for e in history(sfn, arn)]
    assert types[1:6] == ["TaskStateEntered", "TaskScheduled", "TaskStarted", "TaskSubmitted", "TaskSucceeded"]

    arn, token = ask(2)
    sfn.send_task_failure(taskToken=token, error="Denied", cause="no")
    d = finished(sfn, arn)
    assert (d["status"], d["error"], d["cause"]) == ("FAILED", "Denied", "no")

    arn, token = ask(3)
    sfn.stop_execution(executionArn=arn, error="Stop", cause="enough")
    d = sfn.describe_execution(executionArn=arn)
    assert (d["status"], d["error"]) == ("ABORTED", "Stop")
    assert history(sfn, arn)[-1]["type"] == "ExecutionAborted"
    assert error_of(sfn.send_task_success, taskToken=token, output="{}") == "TaskTimedOut"


def test_service_integrations(sandbox):
    sfn, sns, ddb = client(sandbox, "stepfunctions"), client(sandbox, "sns"), client(sandbox, "dynamodb")
    sqs, events, s3 = client(sandbox, "sqs"), client(sandbox, "events"), client(sandbox, "s3")
    topic = sns.create_topic(Name="news")["TopicArn"]
    queue = sqs.create_queue(QueueName="sub")["QueueUrl"]
    queue_arn = sqs.get_queue_attributes(QueueUrl=queue, AttributeNames=["QueueArn"])["Attributes"]["QueueArn"]
    sns.subscribe(TopicArn=topic, Protocol="sqs", Endpoint=queue_arn)
    ddb.create_table(TableName="t", KeySchema=[{"AttributeName": "id", "KeyType": "HASH"}],
                     AttributeDefinitions=[{"AttributeName": "id", "AttributeType": "S"}],
                     BillingMode="PAY_PER_REQUEST")
    s3.create_bucket(Bucket="sfn-bucket")
    child = create(sfn, "child", {"C": {"Type": "Pass", "Parameters": {"twice.$": "$.n"}, "End": True}})

    def task(resource, parameters, path, nxt=None):
        state = {"Type": "Task", "Resource": "arn:aws:states:::" + resource, "Parameters": parameters,
                 "ResultPath": path}
        state.update({"Next": nxt} if nxt else {"End": True})
        return state

    key = {"id": {"S.$": "$.id"}}
    machine = create(sfn, "svc", {
        "Put": task("dynamodb:putItem", {"TableName": "t", "Item": {"id": {"S.$": "$.id"}, "n": {"N": "1"}}},
                    "$.put", "Get"),
        "Get": task("dynamodb:getItem", {"TableName": "t", "Key": key}, "$.item", "Publish"),
        "Publish": task("sns:publish", {"TopicArn": topic, "Message": {"id.$": "$.id"}}, "$.sns", "Event"),
        "Event": task("events:putEvents", {"Entries": [{"Source": "app", "DetailType": "d",
                                                        "Detail": {"id.$": "$.id"}}]}, "$.ev", "Sdk"),
        "Sdk": task("aws-sdk:sqs:getQueueUrl", {"QueueName": "sub"}, "$.url", "Store"),
        "Store": task("aws-sdk:s3:putObject", {"Bucket": "sfn-bucket", "Key": "k", "Body": {"a": 1}},
                      "$.s3", "Load"),
        "Load": task("aws-sdk:s3:getObject", {"Bucket": "sfn-bucket", "Key": "k"}, "$.obj", "Child"),
        "Child": task("states:startExecution.sync:2",
                      {"StateMachineArn": child, "Input": {"n": 2}}, "$.child", "Async"),
        "Async": task("states:startExecution", {"StateMachineArn": child, "Input": {"n": 3}}, "$.async"),
    })
    out = output(run(sfn, machine, {"id": "x"}))
    assert out["item"]["Item"]["id"] == {"S": "x"} and out["sns"]["MessageId"]
    assert out["ev"]["FailedEntryCount"] == 0 and out["url"]["QueueUrl"].endswith("/sub")
    assert json.loads(out["obj"]["Body"]) == {"a": 1}
    assert out["child"]["Status"] == "SUCCEEDED" and out["child"]["Output"] == {"twice": 2}
    assert out["async"]["ExecutionArn"].startswith("arn:aws:states:")
    message = sqs.receive_message(QueueUrl=queue, WaitTimeSeconds=5)["Messages"][0]
    assert json.loads(json.loads(message["Body"])["Message"]) == {"id": "x"}

    missing = create(sfn, "nope", {"S": task("aws-sdk:sqs:sendMessage",
                                             {"QueueUrl": queue + "x", "MessageBody": "m"}, "$")})
    d = run(sfn, missing)
    assert d["error"] == "Sqs.QueueDoesNotExistException", d
    bad_child = create(sfn, "failchild", {"F": {"Type": "Fail", "Error": "E"}})
    parent = create(sfn, "failparent", {"S": task("states:startExecution.sync",
                                                  {"StateMachineArn": bad_child}, "$")})
    d = run(sfn, parent)
    assert d["error"] == "States.TaskFailed" and json.loads(d["cause"])["Status"] == "FAILED"


def test_recursion_is_bounded(sandbox):
    sfn = client(sandbox, "stepfunctions")
    arn = "arn:aws:states:us-east-1:000000000000:stateMachine:self"
    create(sfn, "self", {"S": {"Type": "Task", "Resource": "arn:aws:states:::states:startExecution.sync",
                              "Parameters": {"StateMachineArn": arn}, "End": True}})
    d = run(sfn, arn)
    assert d["status"] == "FAILED"
    assert len(sfn.list_executions(stateMachineArn=arn)["executions"]) <= 17


def test_activities(sandbox):
    sfn = client(sandbox, "stepfunctions")
    activity = sfn.create_activity(name="crunch")["activityArn"]
    assert sfn.create_activity(name="crunch")["activityArn"] == activity
    assert sfn.describe_activity(activityArn=activity)["name"] == "crunch"
    assert [a["name"] for a in sfn.list_activities()["activities"]] == ["crunch"]
    machine = create(sfn, "act", {"A": {"Type": "Task", "Resource": activity, "End": True}})
    arn = sfn.start_execution(stateMachineArn=machine, input='{"n": 1}')["executionArn"]
    task = sfn.get_activity_task(activityArn=activity, workerName="w1")
    assert json.loads(task["input"]) == {"n": 1}
    sfn.send_task_success(taskToken=task["taskToken"], output='{"n": 2}')
    assert output(finished(sfn, arn)) == {"n": 2}
    events = history(sfn, arn)
    assert [e["type"] for e in events][2:5] == ["ActivityScheduled", "ActivityStarted", "ActivitySucceeded"]
    assert events[3]["activityStartedEventDetails"]["workerName"] == "w1"
    sfn.delete_activity(activityArn=activity)
    assert error_of(sfn.get_activity_task, activityArn=activity) == "ActivityDoesNotExist"


def test_express(sandbox):
    sfn = client(sandbox, "stepfunctions")
    machine = create(sfn, "fast", {"A": {"Type": "Pass", "Result": 1, "End": True}}, kind="EXPRESS")
    r = sfn.start_sync_execution(stateMachineArn=machine, input="{}", name="n")
    assert r["status"] == "SUCCEEDED" and r["output"] == "1" and ":express:fast:n:" in r["executionArn"]
    failed = create(sfn, "bad", {"F": {"Type": "Fail", "Error": "E", "Cause": "c"}}, kind="EXPRESS")
    r = sfn.start_sync_execution(stateMachineArn=failed)
    assert (r["status"], r["error"], r["cause"]) == ("FAILED", "E", "c")
    standard = create(sfn, "std", {"A": {"Type": "Succeed"}})
    assert error_of(sfn.start_sync_execution, stateMachineArn=standard) == "StateMachineTypeNotSupported"
    assert error_of(sfn.list_executions, stateMachineArn=machine) == "StateMachineTypeNotSupported"
    assert sfn.start_execution(stateMachineArn=machine, name="n")["executionArn"] != r["executionArn"]


def test_sandboxes_are_isolated(sandbox):
    sfn = client(sandbox, "stepfunctions")
    machine = create(sfn, "iso", {"W": {"Type": "Wait", "Seconds": 600, "End": True}})
    arn = sfn.start_execution(stateMachineArn=machine)["executionArn"]
    url, _ = sandbox
    req = urllib.request.Request(f"{url}/_mcle/sandboxes", data=b'{"id": "other-iso"}', method="POST")
    other = client((url, json.load(urllib.request.urlopen(req))), "stepfunctions")
    assert error_of(other.describe_execution, executionArn=arn) == "ExecutionDoesNotExist"
    assert other.list_state_machines()["stateMachines"] == []


@pytest.fixture
def frozen():
    yield from start({"MCLE_CLOCK": "fixed:2030-01-01T00:00:00Z"})


@pytest.fixture
def enforcing():
    yield from start({"MCLE_IAM": "enforce"})


def anonymous(url, name, **creds):
    return boto3.client(name, endpoint_url=url, region_name="us-east-1",
                        aws_access_key_id=creds.get("aws_access_key_id", "test"),
                        aws_secret_access_key=creds.get("aws_secret_access_key", "test"))


def test_clock_releases_waits_retries_and_timeouts(frozen):
    sfn = anonymous(frozen, "stepfunctions")
    machine = create(sfn, "wait", {
        "W": {"Type": "Wait", "Seconds": 3600, "Next": "T"},
        "T": {"Type": "Wait", "TimestampPath": "$.at", "End": True}})
    arn = sfn.start_execution(stateMachineArn=machine, input='{"at": "2030-01-01T02:00:00Z"}')["executionArn"]
    time.sleep(0.2)
    assert sfn.describe_execution(executionArn=arn)["status"] == "RUNNING"
    advance(frozen, 3600)
    time.sleep(0.2)
    assert sfn.describe_execution(executionArn=arn)["status"] == "RUNNING"
    advance(frozen, 3600)
    d = finished(sfn, arn, 3)
    assert d["status"] == "SUCCEEDED"
    assert (d["stopDate"] - d["startDate"]).total_seconds() == 7200

    activity = sfn.create_activity(name="never")["activityArn"]
    machine = create(sfn, "slow", {"A": {
        "Type": "Task", "Resource": activity, "TimeoutSeconds": 100, "End": True,
        "Retry": [{"ErrorEquals": ["States.Timeout"], "IntervalSeconds": 10, "BackoffRate": 3, "MaxAttempts": 2}]}})
    arn = sfn.start_execution(stateMachineArn=machine)["executionArn"]
    # Two retries, 10 s and 30 s after the timeouts.
    for seconds in [100, 10, 100, 30, 100]:
        assert sfn.describe_execution(executionArn=arn)["status"] == "RUNNING"
        advance(frozen, seconds)
        time.sleep(0.1)
    d = finished(sfn, arn, 3)
    assert (d["status"], d["error"]) == ("FAILED", "States.Timeout")
    assert (d["stopDate"] - d["startDate"]).total_seconds() == 340
    assert [e["type"] for e in history(sfn, arn)].count("ActivityTimedOut") == 3

    machine = create(sfn, "beat", {"A": {"Type": "Task", "Resource": activity, "HeartbeatSeconds": 60,
                                         "End": True}}, TimeoutSeconds=1000)
    arn = sfn.start_execution(stateMachineArn=machine)["executionArn"]
    token = sfn.get_activity_task(activityArn=activity)["taskToken"]
    advance(frozen, 50)
    sfn.send_task_heartbeat(taskToken=token)
    advance(frozen, 50)
    time.sleep(0.1)
    assert sfn.describe_execution(executionArn=arn)["status"] == "RUNNING"
    advance(frozen, 20)
    assert finished(sfn, arn, 3)["error"] == "States.HeartbeatTimeout"

    arn = sfn.start_execution(stateMachineArn=machine)["executionArn"]
    advance(frozen, 1000)
    d = finished(sfn, arn, 3)
    assert (d["status"], d["error"]) == ("TIMED_OUT", "States.Timeout")


def test_state_survives_export_and_import(frozen):
    sfn = anonymous(frozen, "stepfunctions")
    machine = create(sfn, "keep", {"W": {"Type": "Wait", "Seconds": 60, "Next": "D"},
                                   "D": {"Type": "Pass", "Result": "done", "End": True}})
    arn = sfn.start_execution(stateMachineArn=machine)["executionArn"]
    snapshot = urllib.request.urlopen(f"{frozen}/_mcle/state/export").read()
    urllib.request.urlopen(urllib.request.Request(f"{frozen}/_mcle/reset", method="POST", data=b""))
    assert error_of(sfn.describe_execution, executionArn=arn) == "ExecutionDoesNotExist"
    urllib.request.urlopen(urllib.request.Request(f"{frozen}/_mcle/state/import", method="POST", data=snapshot,
                                                  headers={"content-type": "application/json"}))
    assert sfn.describe_execution(executionArn=arn)["status"] == "RUNNING"
    advance(frozen, 60)
    assert output(finished(sfn, arn, 3)) == "done"


def test_tasks_run_as_the_role_under_enforce(enforcing):
    iam, sqs = anonymous(enforcing, "iam"), anonymous(enforcing, "sqs")
    iam.create_user(UserName="admin")
    iam.attach_user_policy(UserName="admin", PolicyArn="arn:aws:iam::aws:policy/AdministratorAccess")
    key = iam.create_access_key(UserName="admin")["AccessKey"]
    creds = {"aws_access_key_id": key["AccessKeyId"], "aws_secret_access_key": key["SecretAccessKey"]}
    sfn = anonymous(enforcing, "stepfunctions", **creds)
    trust = json.dumps({"Version": "2012-10-17", "Statement": [{
        "Effect": "Allow", "Principal": {"Service": "states.amazonaws.com"}, "Action": "sts:AssumeRole"}]})
    role = iam.create_role(RoleName="flow", AssumeRolePolicyDocument=trust)["Role"]["Arn"]
    queue = sqs.create_queue(QueueName="q")["QueueUrl"]
    machine = create(sfn, "send", {"S": {
        "Type": "Task", "Resource": "arn:aws:states:::sqs:sendMessage", "End": True,
        "Parameters": {"QueueUrl": queue, "MessageBody": "hi"}}}, role=role)
    d = run(sfn, machine)
    denied = d["executionArn"]
    assert (d["status"], d["error"]) == ("FAILED", "SQS.AccessDeniedException"), d
    assert "sqs:SendMessage" in d["cause"]
    iam.put_role_policy(RoleName="flow", PolicyName="send", PolicyDocument=json.dumps({
        "Version": "2012-10-17",
        "Statement": [{"Effect": "Allow", "Action": "sqs:SendMessage", "Resource": "arn:aws:sqs:*:*:q"}]}))
    assert run(sfn, machine)["status"] == "SUCCEEDED"

    other = iam.create_role(RoleName="ec2only", AssumeRolePolicyDocument=trust.replace("states.", "ec2."))
    assert error_of(sfn.create_state_machine, name="x", roleArn=other["Role"]["Arn"],
                    definition='{"StartAt":"A","States":{"A":{"Type":"Succeed"}}}') == "AccessDeniedException"
    entries = json.load(urllib.request.urlopen(f"{enforcing}/_mcle/requests"))
    entries = entries if isinstance(entries, list) else entries["requests"]
    assert denied in [e.get("via") for e in entries]


def test_data_that_nests_for_ever_fails_the_execution(mcle):
    sfn = anonymous(mcle, "stepfunctions")
    for state in ({"Type": "Pass", "Parameters": {"a.$": "$"}, "Next": "W"},
                  {"Type": "Pass", "Assign": {"v": {"v.$": "$v"}}, "Next": "W"}):
        start = {"Type": "Pass", "Assign": {"v": 1}, "Next": "W"}
        machine = create(sfn, f"deep{uuid.uuid4().hex[:6]}", {"S": start, "W": state})
        d = run(sfn, machine)
        assert (d["status"], d["error"]) == ("FAILED", "States.DataLimitExceeded"), d
    assert sfn.describe_state_machine(stateMachineArn=machine)["status"] == "ACTIVE"
