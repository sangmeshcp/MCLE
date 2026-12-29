# verifies(L2): aws/ec2: StartInstances, StopInstances, RebootInstances, DescribeInstanceStatus, ModifyInstanceAttribute, DescribeInstanceTypeOfferings
import base64
import json

import pytest
from botocore.exceptions import ClientError

from conftest import start
from test_aws_cloudformation import client, code


def run(ec2, **kwargs):
    return ec2.run_instances(ImageId="ami-12345678", MinCount=1, MaxCount=1, **kwargs)["Instances"][0]["InstanceId"]


def attribute(ec2, instance, name):
    out = ec2.describe_instance_attribute(InstanceId=instance, Attribute=name)
    return out[name[0].upper() + name[1:]].get("Value")


def test_state_and_attributes(sandbox):
    url, sb = sandbox
    ec2 = client(url, "ec2", sb["access_key"])
    one = run(ec2, UserData="hello")
    assert base64.b64decode(attribute(ec2, one, "userData")) == b"hello"
    status = ec2.describe_instance_status(InstanceIds=[one])["InstanceStatuses"][0]
    assert status["InstanceStatus"]["Status"] == "ok" and status["InstanceState"]["Name"] == "running"
    with pytest.raises(ClientError) as e:
        ec2.modify_instance_attribute(InstanceId=one, InstanceType={"Value": "t3.large"})
    assert code(e) == "IncorrectInstanceState"

    out = ec2.stop_instances(InstanceIds=[one])["StoppingInstances"][0]
    assert (out["PreviousState"]["Name"], out["CurrentState"]["Name"]) == ("running", "stopped")
    assert ec2.describe_instance_status(InstanceIds=[one])["InstanceStatuses"] == []
    stopped = ec2.describe_instance_status(IncludeAllInstances=True, Filters=[
        {"Name": "instance-state-name", "Values": ["stopped"]}])["InstanceStatuses"]
    assert [s["InstanceId"] for s in stopped] == [one]
    with pytest.raises(ClientError) as e:
        ec2.reboot_instances(InstanceIds=[one])
    assert code(e) == "IncorrectInstanceState"
    ec2.modify_instance_attribute(InstanceId=one, InstanceType={"Value": "t3.large"})
    ec2.modify_instance_attribute(InstanceId=one, UserData={"Value": b"again"})
    assert attribute(ec2, one, "instanceType") == "t3.large"
    assert ec2.start_instances(InstanceIds=[one])["StartingInstances"][0]["CurrentState"]["Name"] == "running"
    ec2.reboot_instances(InstanceIds=[one])

    ec2.modify_instance_attribute(InstanceId=one, DisableApiStop={"Value": True})
    ec2.modify_instance_attribute(InstanceId=one, Attribute="disableApiTermination", Value="true")
    ec2.modify_instance_attribute(InstanceId=one, SourceDestCheck={"Value": False})
    assert attribute(ec2, one, "disableApiStop") and attribute(ec2, one, "disableApiTermination")
    assert attribute(ec2, one, "sourceDestCheck") is False
    for call in (ec2.stop_instances, ec2.terminate_instances):
        with pytest.raises(ClientError) as e:
            call(InstanceIds=[one])
        assert code(e) == "OperationNotPermitted"
    ec2.modify_instance_attribute(InstanceId=one, DisableApiTermination={"Value": False})
    ec2.terminate_instances(InstanceIds=[one])
    with pytest.raises(ClientError) as e:
        ec2.start_instances(InstanceIds=[one])
    assert code(e) == "IncorrectInstanceState"

    offered = ec2.describe_instance_type_offerings(LocationType="availability-zone", Filters=[
        {"Name": "instance-type", "Values": ["t3.micro"]}])["InstanceTypeOfferings"]
    assert [o["Location"] for o in offered] == ["us-east-1a", "us-east-1b", "us-east-1c"]


@pytest.fixture(scope="module")
def enforcing():
    yield from start({"MCLE_IAM": "enforce"})


def test_iam_enforce(enforcing):
    admin = client(enforcing, "ec2")
    mine, theirs = run(admin), run(admin)
    iam = client(enforcing, "iam")
    iam.create_user(UserName="u")
    key = iam.create_access_key(UserName="u")["AccessKey"]
    iam.put_user_policy(UserName="u", PolicyName="p", PolicyDocument=json.dumps({
        "Version": "2012-10-17", "Statement": [
            {"Effect": "Allow", "Action": ["ec2:StopInstances", "ec2:StartInstances"],
             "Resource": f"arn:aws:ec2:us-east-1:000000000000:instance/{mine}"}]}))
    user = client(enforcing, "ec2", key["AccessKeyId"], key["SecretAccessKey"])
    user.stop_instances(InstanceIds=[mine])
    user.start_instances(InstanceIds=[mine])
    for call, kwargs in [(user.stop_instances, {"InstanceIds": [mine, theirs]}),
                         (user.reboot_instances, {"InstanceIds": [mine]}),
                         (user.modify_instance_attribute,
                          {"InstanceId": mine, "SourceDestCheck": {"Value": False}})]:
        with pytest.raises(ClientError) as e:
            call(**kwargs)
        assert code(e) in ("UnauthorizedOperation", "AccessDenied")
