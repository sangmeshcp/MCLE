# verifies(L2): aws/iam: PutUserPolicy, PassRole
"""Under enforce, a grant on one of these resources allows it and denies its sibling, and what a
stack or state machine does is judged as its role on the resource it touches."""
import json
import time
import uuid

import pytest
import requests
from botocore.exceptions import ClientError

from conftest import start
from test_aws_iam_resources import allowed, arn, client, user


@pytest.fixture(scope="module")
def url():
    yield from start({"MCLE_IAM": "enforce"})


def unique(prefix):
    return f"{prefix}{uuid.uuid4().hex[:8]}"


def role(url, service, *statements):
    iam, name = client(url, "iam"), unique("r")
    made = iam.create_role(RoleName=name, AssumeRolePolicyDocument=json.dumps({
        "Version": "2012-10-17", "Statement": [{"Effect": "Allow", "Principal": {"Service": service},
                                                 "Action": "sts:AssumeRole"}]}))["Role"]["Arn"]
    iam.put_role_policy(RoleName=name, PolicyName="p", PolicyDocument=json.dumps(
        {"Version": "2012-10-17", "Statement": list(statements)}))
    return made


def allow(action, resource, **more):
    return {"Effect": "Allow", "Action": action, "Resource": resource, **more}


def passing(to, role_arn):
    return allow("iam:PassRole", role_arn, Condition={"StringEquals": {"iam:PassedToService": to}})


@pytest.mark.parametrize("service,method,kwargs,action,resource", [
    ("ses", "send_email", lambda n: {"Source": f"{n}@example.com", "Destination": {"ToAddresses": ["a@example.com"]},
                                     "Message": {"Subject": {"Data": "s"}, "Body": {"Text": {"Data": "b"}}}},
     "ses:SendEmail", lambda n: arn("ses", f"identity/{n}@example.com")),
    ("ses", "send_email", lambda n: {"Source": f"Name <{n}@example.com>",
                                     "Destination": {"ToAddresses": ["a@example.com"]},
                                     "Message": {"Subject": {"Data": "s"}, "Body": {"Text": {"Data": "b"}}}},
     "ses:SendEmail", lambda n: arn("ses", f"identity/{n}@example.com")),
    ("ses", "delete_identity", lambda n: {"Identity": f"{n}@example.com"},
     "ses:DeleteIdentity", lambda n: arn("ses", f"identity/{n}@example.com")),
    ("sesv2", "get_email_identity", lambda n: {"EmailIdentity": f"{n}.example"},
     "ses:GetEmailIdentity", lambda n: arn("ses", f"identity/{n}.example")),
    ("sesv2", "send_email", lambda n: {"FromEmailAddress": f"{n}@example.com",
                                       "Destination": {"ToAddresses": ["a@example.com"]},
                                       "Content": {"Simple": {"Subject": {"Data": "s"},
                                                              "Body": {"Text": {"Data": "b"}}}}},
     "ses:SendEmail", lambda n: arn("ses", f"identity/{n}@example.com")),
    ("stepfunctions", "describe_state_machine", lambda n: {"stateMachineArn": arn("states", f"stateMachine:{n}")},
     "states:DescribeStateMachine", lambda n: arn("states", f"stateMachine:{n}")),
    ("stepfunctions", "start_execution", lambda n: {"stateMachineArn": arn("states", f"stateMachine:{n}")},
     "states:StartExecution", lambda n: arn("states", f"stateMachine:{n}")),
    ("cloudformation", "describe_stacks", lambda n: {"StackName": n},
     "cloudformation:DescribeStacks", lambda n: arn("cloudformation", f"stack/{n}/*")),
    ("cloudformation", "delete_stack", lambda n: {"StackName": n},
     "cloudformation:DeleteStack", lambda n: arn("cloudformation", f"stack/{n}/*")),
])
def test_grant_on_one_resource(url, service, method, kwargs, action, resource):
    a, b = unique("a"), unique("b")
    mine = client(url, service, **user(url, [action], resource(a)))
    assert allowed(lambda: getattr(mine, method)(**kwargs(a))), "denied on the granted resource"
    assert not allowed(lambda: getattr(mine, method)(**kwargs(b))), "allowed on a sibling"


@pytest.mark.parametrize("method,action", [
    ("get_template", "ses:GetTemplate"), ("delete_template", "ses:DeleteTemplate")])
def test_ses_v1_template_operations_take_no_resource(url, method, action):
    # The service authorization reference lists no resource type for them.
    name = unique("t")
    anywhere = client(url, "ses", **user(url, [action], "*"))
    one = client(url, "ses", **user(url, [action], arn("ses", f"template/{name}")))
    assert allowed(lambda: getattr(anywhere, method)(TemplateName=name))
    assert not allowed(lambda: getattr(one, method)(TemplateName=name))


def test_a_text_message_is_on_no_topic(url):
    topic = client(url, "sns").create_topic(Name=unique("t"))["TopicArn"]
    one = client(url, "sns", **user(url, ["sns:Publish"], topic))
    anywhere = client(url, "sns", **user(url, ["sns:Publish"], "*"))
    one.publish(TopicArn=topic, Message="m")
    assert not allowed(lambda: one.publish(PhoneNumber="+15555550100", Message="m"))
    anywhere.publish(PhoneNumber="+15555550100", Message="m")


def settled(call, pending):
    for _ in range(300):
        state = call()
        if state not in pending:
            return state
        time.sleep(0.02)
    raise AssertionError(f"still {state}")


def machine(queue):
    return json.dumps({"StartAt": "s", "States": {"s": {
        "Type": "Task", "Resource": "arn:aws:states:::sqs:sendMessage",
        "Parameters": {"QueueUrl": queue, "MessageBody": "m"}, "End": True}}})


def test_a_state_machine_acts_as_its_role(url):
    sqs, sfn = client(url, "sqs"), client(url, "stepfunctions")
    a, b = (sqs.create_queue(QueueName=unique(n))["QueueUrl"] for n in ("qa", "qb"))
    worker = role(url, "states.amazonaws.com", allow("sqs:SendMessage", arn("sqs", a.rsplit("/", 1)[1])))
    name = unique("m")
    mine = arn("states", f"stateMachine:{name}")
    maker = client(url, "stepfunctions", **user(url, ["states:*"], "*"))
    with pytest.raises(ClientError) as e:
        maker.create_state_machine(name=name, definition=machine(a), roleArn=worker)
    assert "iam:PassRole" in e.value.response["Error"]["Message"]

    def with_pass(to):
        return client(url, "stepfunctions", **user(url, ["states:*"], mine, extra=[passing(to, worker)]))

    wrong = with_pass("lambda.amazonaws.com")
    assert not allowed(lambda: wrong.create_state_machine(name=name, definition=machine(a), roleArn=worker))
    passer = with_pass("states.amazonaws.com")
    passer.create_state_machine(name=name, definition=machine(a), roleArn=worker)
    other = role(url, "states.amazonaws.com")
    assert not allowed(lambda: passer.update_state_machine(stateMachineArn=mine, roleArn=other))
    passer.update_state_machine(stateMachineArn=mine, roleArn=worker)

    def run():
        started = sfn.start_execution(stateMachineArn=mine)["executionArn"]
        return settled(lambda: sfn.describe_execution(executionArn=started)["status"], {"RUNNING"})

    assert run() == "SUCCEEDED"
    passer.update_state_machine(stateMachineArn=mine, definition=machine(b))
    assert run() == "FAILED", "the role reached a sibling of the queue it was granted"


def test_a_stack_acts_as_its_role(url):
    a, b = unique("qa"), unique("qb")
    deploy = role(url, "cloudformation.amazonaws.com", allow("sqs:*", arn("sqs", a)))
    cfn = client(url, "cloudformation", **user(
        url, ["cloudformation:*"], "*", extra=[passing("cloudformation.amazonaws.com", deploy)]))

    def create(queue):
        name = unique("s")
        cfn.create_stack(StackName=name, RoleARN=deploy, TemplateBody=json.dumps(
            {"Resources": {"Q": {"Type": "AWS::SQS::Queue", "Properties": {"QueueName": queue}}}}))
        return settled(lambda: cfn.describe_stacks(StackName=name)["Stacks"][0]["StackStatus"],
                       {"CREATE_IN_PROGRESS", "ROLLBACK_IN_PROGRESS"})

    assert create(a) == "CREATE_COMPLETE"
    assert create(b) == "ROLLBACK_COMPLETE", "the role reached a sibling of the queue it was granted"
    other = role(url, "cloudformation.amazonaws.com")
    assert not allowed(lambda: cfn.create_change_set(
        StackName=unique("s"), ChangeSetName="c", ChangeSetType="CREATE", RoleARN=other,
        TemplateBody=json.dumps({"Resources": {"Q": {"Type": "AWS::SQS::Queue"}}})))
