# verifies(L2): aws/fis: CreateExperimentTemplate, GetExperimentTemplate, UpdateExperimentTemplate
# verifies(L2): aws/fis: DeleteExperimentTemplate, ListExperimentTemplates, StartExperiment, GetExperiment
# verifies(L2): aws/fis: StopExperiment, ListExperiments, TagResource, UntagResource, ListTagsForResource
"""FIS over boto3: actions act on EC2 instances of the same emulator."""
import time

import pytest
from botocore.exceptions import ClientError

from test_aws_iam_resources import client

ROLE = "arn:aws:iam::000000000000:role/fis"


def code(call, **kwargs):
    with pytest.raises(ClientError) as e:
        call(**kwargs)
    return e.value.response["Error"]["Code"]


def wait(check, what):
    deadline = time.time() + 15
    while time.time() < deadline:
        out = check()
        if out:
            return out
        time.sleep(0.05)
    raise AssertionError(f"timed out waiting for {what}")


def state(ec2, instance):
    return ec2.describe_instances(InstanceIds=[instance])["Reservations"][0]["Instances"][0]["State"]["Name"]


def test_templates_and_experiments(mcle):
    fis, ec2 = client(mcle, "fis"), client(mcle, "ec2")
    cw = client(mcle, "cloudwatch")
    image = ec2.describe_images()["Images"][0]["ImageId"]
    run = ec2.run_instances(ImageId=image, MinCount=1, MaxCount=1, TagSpecifications=[
        {"ResourceType": "instance", "Tags": [{"Key": "chaos", "Value": "fis-test"}]}])
    instance = run["Instances"][0]["InstanceId"]
    wait(lambda: state(ec2, instance) == "running", "the instance")

    targets = {"app": {"resourceType": "aws:ec2:instance", "resourceTags": {"chaos": "fis-test"},
                       "selectionMode": "ALL"}}
    actions = {
        "stop": {"actionId": "aws:ec2:stop-instances", "targets": {"Instances": "app"}},
        "pause": {"actionId": "aws:fis:wait", "parameters": {"duration": "PT1S"}, "startAfter": ["stop"]},
    }
    common = dict(description="d", roleArn=ROLE, stopConditions=[{"source": "none"}])
    assert code(fis.create_experiment_template, clientToken="x", targets={}, actions={
        "a": {"actionId": "aws:ssm:send-command"}}, **common) == "ValidationException"
    template = fis.create_experiment_template(clientToken="one", targets=targets, actions=actions,
                                              tags={"a": "1"}, **common)["experimentTemplate"]
    assert fis.create_experiment_template(clientToken="one", targets=targets, actions=actions,
                                          **common)["experimentTemplate"]["id"] == template["id"]
    fis.update_experiment_template(id=template["id"], description="changed")
    assert fis.get_experiment_template(id=template["id"])["experimentTemplate"]["description"] == "changed"
    assert [t["id"] for t in fis.list_experiment_templates()["experimentTemplates"]] == [template["id"]]
    fis.tag_resource(resourceArn=template["arn"], tags={"b": "2"})
    fis.untag_resource(resourceArn=template["arn"], tagKeys=["a"])
    assert fis.list_tags_for_resource(resourceArn=template["arn"])["tags"] == {"b": "2"}

    def run_to_end(experiment):
        def ended():
            got = fis.get_experiment(id=experiment)["experiment"]
            return got if got["state"]["status"] in ("completed", "failed", "stopped") else None
        return wait(ended, "the experiment")

    experiment = fis.start_experiment(clientToken="e1", experimentTemplateId=template["id"])["experiment"]
    done = run_to_end(experiment["id"])
    assert done["state"]["status"] == "completed", done
    assert done["targets"]["app"]["resourceArns"][0].endswith(instance)
    assert done["actions"]["pause"]["state"]["status"] == "completed"
    wait(lambda: state(ec2, instance) == "stopped", "the stop")
    assert code(fis.stop_experiment, id=experiment["id"]) == "ConflictException"

    # StopExperiment starts stopped instances again.
    ec2.start_instances(InstanceIds=[instance])
    actions = {"stop": {"actionId": "aws:ec2:stop-instances", "targets": {"Instances": "app"},
                        "parameters": {"startInstancesAfterDuration": "PT1H"}}}
    fis.update_experiment_template(id=template["id"], actions=actions)
    long = fis.start_experiment(clientToken="e2", experimentTemplateId=template["id"])["experiment"]["id"]
    wait(lambda: state(ec2, instance) in ("stopping", "stopped"), "the second stop")
    fis.stop_experiment(id=long)
    got = run_to_end(long)
    assert got["state"]["status"] == "stopped"
    wait(lambda: state(ec2, instance) in ("pending", "running"), "the restart")

    cw.put_metric_alarm(AlarmName="guard", MetricName="m", Namespace="n", Statistic="Sum", Period=60,
                        EvaluationPeriods=1, Threshold=1, ComparisonOperator="GreaterThanThreshold")
    cw.set_alarm_state(AlarmName="guard", StateValue="ALARM", StateReason="t")
    fis.update_experiment_template(id=template["id"], stopConditions=[
        {"source": "aws:cloudwatch:alarm",
         "value": "arn:aws:cloudwatch:us-east-1:000000000000:alarm:guard"}])
    guarded = fis.start_experiment(clientToken="e3", experimentTemplateId=template["id"])["experiment"]["id"]
    got = run_to_end(guarded)
    assert got["state"] == {"status": "stopped", "reason": "A stop condition was met."}, got
    assert got["actions"]["stop"]["state"]["status"] == "cancelled"
    assert len(fis.list_experiments(experimentTemplateId=template["id"])["experiments"]) == 3
    fis.delete_experiment_template(id=template["id"])
    assert code(fis.get_experiment_template, id=template["id"]) == "ResourceNotFoundException"
