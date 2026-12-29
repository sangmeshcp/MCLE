# verifies(L2): aws/sfn: TestState, ValidateStateMachineDefinition
# verifies(L2): aws/sfn: CreateStateMachineAlias, DescribeStateMachineAlias, UpdateStateMachineAlias
# verifies(L2): aws/sfn: DeleteStateMachineAlias, ListStateMachineAliases
import json
import re

import boto3
import pytest
from botocore.config import Config
from botocore.exceptions import ClientError

from conftest import start
from test_aws_stepfunctions import ROLE, anonymous, client, create, error_of, finished, history, output, run

LANGUAGE = {"QueryLanguage": "JSONata"}


def jsonata(sfn, name, states, **extra):
    return create(sfn, name, states, **LANGUAGE, **extra)


def validate(sfn, definition):
    return sfn.validate_state_machine_definition(definition=json.dumps(definition))


def test_data_flow_variables_and_choice(sandbox):
    sfn = client(sandbox, "stepfunctions")
    machine = jsonata(sfn, "order", {
        "Total": {"Type": "Pass", "Next": "Size",
                  "Assign": {"total": "{% $sum($states.input.items.(price * qty)) %}",
                             "customer": "{% $states.input.customer %}",
                             "name": "{% $states.context.Execution.Name %}"},
                  "Output": {"lines": "{% $states.input.items.sku[] %}",
                             "label": "{% $uppercase($states.input.customer) & '-' & $count($states.input.items) %}",
                             "fixed": [1, "two", True, None]}},
        "Size": {"Type": "Choice", "Default": "Small", "Choices": [
            {"Condition": "{% $total > 100 %}", "Next": "Big", "Assign": {"size": "big"},
             "Output": "{% $merge([$states.input, {'vip': true}]) %}"}]},
        "Small": {"Type": "Fail", "Error": "{% 'Too' & 'Small' %}", "Cause": "{% $string($total) %}"},
        "Big": {"Type": "Succeed", "Output": {"total": "{% $total %}", "size": "{% $size %}",
                                              "was": "{% $states.input %}", "who": "{% $customer %}",
                                              "name": "{% $name %}"}},
    })
    d = run(sfn, machine, {"customer": "ada", "items": [{"sku": "a", "price": 60, "qty": 2}]})
    out = output(d)
    assert out["total"] == 120 and out["size"] == "big" and out["who"] == "ada" and out["name"] == d["name"]
    assert out["was"] == {"lines": ["a"], "label": "ADA-1", "fixed": [1, "two", True, None], "vip": True}
    d = run(sfn, machine, {"customer": "bo", "items": [{"sku": "b", "price": 1, "qty": 3}]})
    assert (d["status"], d["error"], d["cause"]) == ("FAILED", "TooSmall", "3")


def test_one_state_in_jsonata_reads_variables_of_jsonpath_states(sandbox):
    sfn = client(sandbox, "stepfunctions")
    machine = create(sfn, "mixed", {
        "A": {"Type": "Pass", "Assign": {"seen.$": "$.n"}, "Next": "B"},
        "B": {"Type": "Pass", "QueryLanguage": "JSONata", "Assign": {"twice": "{% $seen * 2 %}"},
              "Output": "{% $states.input %}", "Next": "C"},
        "C": {"Type": "Pass", "Parameters": {"seen.$": "$seen", "twice.$": "$twice", "n.$": "$.n"}, "End": True},
    })
    assert output(run(sfn, machine, {"n": 4})) == {"seen": 4, "twice": 8, "n": 4}


def test_functions_step_functions_adds(sandbox):
    sfn = client(sandbox, "stepfunctions")
    machine = jsonata(sfn, "functions", {"A": {"Type": "Pass", "End": True, "Output": {
        "partition": "{% $partition([1,2,3,4,5], 2) %}", "range": "{% $range(1, 9, 3) %}",
        "hash": "{% $hash('input', 'SHA-1') %}", "seeded": "{% $random(7) = $random(7) %}",
        "random": "{% $random() %}", "uuid": "{% $uuid() %}", "parsed": "{% $parse('{\"a\":[1]}') %}",
        "now": "{% $millis() > 0 %}"}}})
    out = output(run(sfn, machine))
    assert out["partition"] == [[1, 2], [3, 4], [5]] and out["range"] == [1, 4, 7]
    assert out["hash"] == "140f86aae51ab9e1cda9b4254fe98a74eb54c1a1" and out["seeded"] is True
    assert 0 <= out["random"] < 1 and out["parsed"] == {"a": [1]} and out["now"] is True
    assert re.fullmatch(r"[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}", out["uuid"])


def test_tasks_map_parallel_and_errors(sandbox):
    sfn, sqs = client(sandbox, "stepfunctions"), client(sandbox, "sqs")
    queue = sqs.create_queue(QueueName="jobs")["QueueUrl"]
    machine = jsonata(sfn, "jobs", {
        "Send": {"Type": "Task", "Resource": "arn:aws:states:::sqs:sendMessage", "Next": "Each",
                 "TimeoutSeconds": "{% $states.input.patience %}",
                 "Arguments": {"QueueUrl": queue, "MessageBody": "{% $string($states.input.items) %}"},
                 "Assign": {"sent": "{% $exists($states.result.MessageId) %}"},
                 "Output": "{% $states.input %}"},
        "Each": {"Type": "Map", "Items": "{% $states.input.items %}", "MaxConcurrency": "{% 2 %}", "Next": "Both",
                 "ItemSelector": {"v": "{% $states.context.Map.Item.Value %}",
                                  "i": "{% $states.context.Map.Item.Index %}",
                                  "of": "{% $count($states.input.items) %}"},
                 "ItemProcessor": {"StartAt": "I", "States": {"I": {
                     "Type": "Pass", "End": True,
                     "Output": "{% $states.input.v & $states.input.i & '/' & $states.input.of %}"}}},
                 "Output": {"each": "{% $states.result %}", "sent": "{% $sent %}"}},
        "Both": {"Type": "Parallel", "Arguments": "{% $states.input.each %}", "End": True,
                 "Branches": [{"StartAt": "L", "States": {"L": {"Type": "Succeed", "Output": "{% $count($states.input) %}"}}},
                              {"StartAt": "R", "States": {"R": {"Type": "Wait", "Seconds": "{% 0 %}", "End": True}}}]},
    })
    arn = sfn.start_execution(stateMachineArn=machine, input=json.dumps(
        {"items": ["a", "b"], "patience": 30}))["executionArn"]
    assert output(finished(sfn, arn)) == [2, ["a0/2", "b1/2"]]
    assert sqs.receive_message(QueueUrl=queue)["Messages"][0]["Body"] == '["a","b"]'
    scheduled = [e for e in history(sfn, arn) if e["type"] == "TaskScheduled"][0]
    assert scheduled["taskScheduledEventDetails"]["timeoutInSeconds"] == 30


def test_query_evaluation_errors_are_caught_or_fail(sandbox):
    sfn = client(sandbox, "stepfunctions")
    machine = jsonata(sfn, "errors", {
        "A": {"Type": "Task", "Resource": "arn:aws:states:::sqs:sendMessage", "End": True,
              "Arguments": {"QueueUrl": "{% $states.input.missing %}", "MessageBody": "x"},
              "Catch": [{"ErrorEquals": ["States.QueryEvaluationError"], "Next": "B",
                         "Output": "{% $states.errorOutput %}", "Assign": {"was": "{% $states.input %}"}}]},
        "B": {"Type": "Pass", "End": True, "Output": {"error": "{% $states.input.Error %}",
                                                     "cause": "{% $states.input.Cause %}", "was": "{% $was %}"}},
    })
    out = output(run(sfn, machine, {"n": 1}))
    assert out["error"] == "States.QueryEvaluationError" and out["was"] == {"n": 1}
    assert "returned nothing" in out["cause"] and "Arguments" in out["cause"]
    for name, state in [
        ("type", {"Type": "Pass", "End": True, "Output": "{% 1 + 'a' %}"}),
        ("boolean", {"Type": "Choice", "Choices": [{"Condition": "{% 'yes' %}", "Next": "S"}]}),
        ("forever", {"Type": "Pass", "End": True, "Output": "{% ($f := function(){$f()}; $f()) %}"}),
        ("deep", {"Type": "Pass", "End": True, "Output": "{% ($f := function($n){1 + $f($n)}; $f(1)) %}"}),
        ("huge", {"Type": "Pass", "End": True, "Output": "{% $count([1..9999999]) %}"}),
    ]:
        states = {"A": state, "S": {"Type": "Succeed"}} if name == "boolean" else {"A": state}
        d = run(sfn, jsonata(sfn, name, states))
        assert (d["status"], d["error"]) == ("FAILED", "States.QueryEvaluationError"), (name, d)


def state(**fields):
    return {"QueryLanguage": "JSONata", "StartAt": "A", "States": {"A": {"Type": "Pass", "End": True, **fields}}}


@pytest.mark.parametrize("definition,reason", [
    (state(Output="{% 1 + %}"), "S02"),
    (state(Output="{% $states.input"), "must end with"),
    (state(Output="{% $eval('1') %}"), "$eval"),
    (state(Output="{% orderId %}"), "top level"),
    (state(Output="{% $.orderId %}"), "top level"),
    (state(Output="{% $states.result %}"), "$states.result"),
    (state(Output="{% $states.errorOutput %}"), "$states.errorOutput"),
    (state(Assign={"states": 1}), "variable name"),
    (state(Parameters={}), "Parameters"),
    (state(InputPath="$"), "InputPath"),
    ({"StartAt": "A", "States": {"A": {"Type": "Pass", "End": True, "Output": {}}}}, "Output"),
    ({"QueryLanguage": "XPath", "StartAt": "A", "States": {"A": {"Type": "Succeed"}}}, "QueryLanguage"),
    ({"QueryLanguage": "JSONata", "StartAt": "A", "States": {
        "A": {"Type": "Choice", "Choices": [{"Variable": "$.a", "IsPresent": True, "Next": "A"}]}}}, "Variable"),
])
def test_validation_at_creation_and_in_test_state(sandbox, definition, reason):
    sfn = client(sandbox, "stepfunctions")
    checked = validate(sfn, definition)
    assert checked["result"] == "FAIL", definition
    text = " ".join(d["message"] + " " + d["location"] for d in checked["diagnostics"])
    assert reason in text, text
    assert error_of(sfn.create_state_machine, name="bad", definition=json.dumps(definition),
                    roleArn=ROLE) == "InvalidDefinition"
    assert error_of(sfn.test_state, definition=json.dumps(definition), stateName="A",
                    roleArn=ROLE) == "InvalidDefinition"


def test_test_state(sandbox):
    sfn, sqs = client(sandbox, "stepfunctions"), client(sandbox, "sqs")
    queue = sqs.create_queue(QueueName="t")["QueueUrl"]

    def one(definition, payload=None, **kwargs):
        return sfn.test_state(definition=json.dumps(definition), input=json.dumps(payload or {}), **kwargs)

    r = one({"Type": "Pass", "QueryLanguage": "JSONata", "Output": "{% $states.input.n + $k %}", "Next": "X"},
            {"n": 1}, variables='{"k": 2}')
    assert (r["status"], r["output"], r["nextState"]) == ("SUCCEEDED", "3", "X")
    send = {"Type": "Task", "Resource": "arn:aws:states:::sqs:sendMessage", "End": True,
            "Parameters": {"QueueUrl": queue, "MessageBody.$": "$.m"},
            "ResultSelector": {"id.$": "$.MessageId"}, "ResultPath": "$.sent"}
    r = one(send, {"m": "hello"}, roleArn=ROLE, inspectionLevel="DEBUG")
    assert r["status"] == "SUCCEEDED" and json.loads(r["output"])["sent"]["id"]
    seen = r["inspectionData"]
    assert json.loads(seen["afterParameters"])["MessageBody"] == "hello"
    assert "MessageId" in json.loads(seen["result"]) and "id" in json.loads(seen["afterResultSelector"])
    assert sqs.receive_message(QueueUrl=queue)["Messages"][0]["Body"] == "hello"

    failing = {**send, "Retry": [{"ErrorEquals": ["SQS.QueueDoesNotExistException"]}],
               "Catch": [{"ErrorEquals": ["States.ALL"], "Next": "Z", "ResultPath": "$.e"}]}
    failing["Parameters"] = {"QueueUrl": queue + "-none", "MessageBody.$": "$.m"}
    r = one(failing, {"m": "x"}, roleArn=ROLE)
    assert r["status"] in ("RETRIABLE", "CAUGHT_ERROR") and r["error"].startswith("SQS."), r
    del failing["Retry"]
    r = one(failing, {"m": "x"}, roleArn=ROLE)
    assert (r["status"], r["nextState"]) == ("CAUGHT_ERROR", "Z") and "Error" in json.loads(r["output"])["e"]

    r = one({"Type": "Fail", "Error": "E", "Cause": "c"})
    assert (r["status"], r["error"], r["cause"]) == ("FAILED", "E", "c")
    r = one({"QueryLanguage": "JSONata", "Type": "Choice", "Default": "D",
             "Choices": [{"Condition": "{% $states.input.n > 1 %}", "Next": "Y"}]}, {"n": 2})
    assert (r["status"], r["nextState"]) == ("SUCCEEDED", "Y")
    r = one({"QueryLanguage": "JSONata", "Type": "Pass", "End": True, "Output": "{% $states.input.none %}"})
    assert (r["status"], r["error"]) == ("FAILED", "States.QueryEvaluationError")
    assert error_of(sfn.test_state, definition=json.dumps(send)) == "ValidationException"


def test_aliases(sandbox):
    sfn = client(sandbox, "stepfunctions")
    machine = create(sfn, "aliased", {"A": {"Type": "Pass", "Result": 1, "End": True}})
    one = sfn.publish_state_machine_version(stateMachineArn=machine)["stateMachineVersionArn"]
    sfn.update_state_machine(stateMachineArn=machine, definition=json.dumps(
        {"StartAt": "A", "States": {"A": {"Type": "Pass", "Result": 2, "End": True}}}))
    two = sfn.publish_state_machine_version(stateMachineArn=machine)["stateMachineVersionArn"]

    def route(*entries):
        return [{"stateMachineVersionArn": v, "weight": w} for v, w in entries]

    alias = sfn.create_state_machine_alias(name="live", routingConfiguration=route((one, 100)))
    arn = alias["stateMachineAliasArn"]
    assert arn == machine + ":live"
    assert error_of(sfn.create_state_machine_alias, name="live",
                    routingConfiguration=route((two, 100))) == "ConflictException"
    assert error_of(sfn.create_state_machine_alias, name="x",
                    routingConfiguration=route((one, 50))) == "ValidationException"
    assert output(run(sfn, arn)) == 1
    sfn.update_state_machine_alias(stateMachineAliasArn=arn, routingConfiguration=route((two, 100)))
    d = run(sfn, arn)
    assert output(d) == 2 and d["stateMachineAliasArn"] == arn and d["stateMachineVersionArn"] == two
    assert [e["executionArn"] for e in sfn.list_executions(stateMachineArn=arn)["executions"]][0] == d["executionArn"]
    assert sfn.describe_state_machine_alias(stateMachineAliasArn=arn)["routingConfiguration"] == route((two, 100))
    assert [a["stateMachineAliasArn"] for a in
            sfn.list_state_machine_aliases(stateMachineArn=machine)["stateMachineAliases"]] == [arn]
    assert error_of(sfn.delete_state_machine_version, stateMachineVersionArn=two) == "ConflictException"
    sfn.delete_state_machine_alias(stateMachineAliasArn=arn)
    assert error_of(sfn.describe_state_machine_alias, stateMachineAliasArn=arn) == "ResourceNotFound"
    assert error_of(sfn.start_execution, stateMachineArn=arn) == "StateMachineDoesNotExist"


@pytest.fixture
def enforcing():
    yield from start({"MCLE_IAM": "enforce"})


def test_test_state_and_aliases_need_permission(enforcing):
    iam = anonymous(enforcing, "iam")
    iam.create_user(UserName="u")
    key = iam.create_access_key(UserName="u")["AccessKey"]
    # Without this, TestState goes to the host `sync-localhost`.
    sfn = boto3.client("stepfunctions", endpoint_url=enforcing, region_name="us-east-1",
                       aws_access_key_id=key["AccessKeyId"], aws_secret_access_key=key["SecretAccessKey"],
                       config=Config(inject_host_prefix=False))
    definition = json.dumps({"Type": "Succeed"})
    machine = "arn:aws:states:us-east-1:000000000000:stateMachine:m"
    with pytest.raises(ClientError) as e:
        sfn.test_state(definition=definition)
    assert e.value.response["Error"]["Code"] == "AccessDeniedException"
    assert error_of(sfn.list_state_machine_aliases, stateMachineArn=machine) == "AccessDeniedException"
    iam.put_user_policy(UserName="u", PolicyName="p", PolicyDocument=json.dumps({
        "Version": "2012-10-17", "Statement": [{"Effect": "Allow", "Resource": "*",
                                                "Action": ["states:TestState", "states:ListStateMachineAliases"]}]}))
    assert sfn.test_state(definition=definition)["status"] == "SUCCEEDED"
    assert error_of(sfn.list_state_machine_aliases, stateMachineArn=machine) == "StateMachineDoesNotExist"
