# verifies(L2): aws/ec2: DescribeImages, CreateImage, RegisterImage, DeregisterImage, CopyImage, ModifyImageAttribute, DescribeImageAttribute, EnableImageDeprecation, DisableImageDeprecation
# verifies(L2): aws/ssm: public AMI parameters
import json

import boto3
import pytest
from botocore.exceptions import ClientError

from conftest import start
from test_aws_cloudformation import client, code


def latest(ec2, owner, name):
    found = ec2.describe_images(Owners=[owner], Filters=[
        {"Name": "name", "Values": [name]}, {"Name": "virtualization-type", "Values": ["hvm"]},
        {"Name": "root-device-type", "Values": ["ebs"]}])["Images"]
    assert found, name
    return max(found, key=lambda i: i["CreationDate"])


def in_region(url, key, region):
    return boto3.client("ec2", endpoint_url=url, region_name=region, aws_access_key_id=key,
                        aws_secret_access_key="test")


def test_public_images(sandbox):
    url, sb = sandbox
    ec2 = client(url, "ec2", sb["access_key"])
    al = latest(ec2, "amazon", "al2023-ami-2023.*-x86_64")
    assert al["Public"] and al["ImageOwnerAlias"] == "amazon" and al["RootDeviceName"] == "/dev/xvda"
    jammy = latest(ec2, "099720109477", "ubuntu/images/hvm-ssd*/ubuntu-jammy-22.04-amd64-server-*")
    assert jammy["Architecture"] == "x86_64" and jammy["BlockDeviceMappings"][0]["Ebs"]["VolumeSize"] == 8
    win = latest(ec2, "amazon", "Windows_Server-2022-English-Full-Base-*")
    assert win["Platform"] == "windows"
    assert latest(ec2, "amazon", "amzn2-ami-hvm-*-x86_64-gp2")["ImageId"] != al["ImageId"]
    assert ec2.describe_images(ImageIds=[al["ImageId"]])["Images"][0]["Name"] == al["Name"]
    assert ec2.describe_images(Owners=["self"])["Images"] == []
    other = in_region(url, sb["access_key"], "eu-west-1")
    assert latest(other, "amazon", "al2023-ami-2023.*-x86_64")["ImageId"] != al["ImageId"]
    with pytest.raises(ClientError) as e:
        ec2.describe_images(ImageIds=["ami-0123456789abcdef0"])
    assert code(e) == "InvalidAMIID.NotFound"

    ssm = client(url, "ssm", sb["access_key"])
    path = "/aws/service/ami-amazon-linux-latest/"
    got = ssm.get_parameter(Name=path + "al2023-ami-kernel-default-x86_64")["Parameter"]
    assert got["Value"] == al["ImageId"]
    names = [p["Name"] for p in ssm.get_parameters_by_path(Path=path)["Parameters"]]
    assert path + "amzn2-ami-hvm-x86_64-gp2" in names
    assert ssm.get_parameters(Names=[path + "nothing"])["InvalidParameters"] == [path + "nothing"]

    # An instance takes its root device from a known image, and unknown ids still launch.
    run = ec2.run_instances(ImageId=jammy["ImageId"], MinCount=1, MaxCount=1,
                            BlockDeviceMappings=[{"DeviceName": "/dev/sda1", "Ebs": {"VolumeSize": 20}}])
    instance = run["Instances"][0]
    assert instance["RootDeviceName"] == "/dev/sda1" and len(instance["BlockDeviceMappings"]) == 1
    ec2.run_instances(ImageId="ami-12345678", MinCount=1, MaxCount=1)


def test_own_images(sandbox):
    url, sb = sandbox
    ec2 = client(url, "ec2", sb["access_key"])
    instance = ec2.run_instances(ImageId="ami-12345678", MinCount=1, MaxCount=1, BlockDeviceMappings=[
        {"DeviceName": "/dev/sdf", "Ebs": {"VolumeSize": 4}}])["Instances"][0]["InstanceId"]
    made = ec2.create_image(InstanceId=instance, Name="golden", TagSpecifications=[
        {"ResourceType": "image", "Tags": [{"Key": "a", "Value": "1"}]},
        {"ResourceType": "snapshot", "Tags": [{"Key": "s", "Value": "2"}]}])["ImageId"]
    image = ec2.describe_images(Owners=["self"], Filters=[{"Name": "tag:a", "Values": ["1"]}])["Images"][0]
    assert image["ImageId"] == made and not image["Public"] and image["State"] == "available"
    snapshots = [m["Ebs"]["SnapshotId"] for m in image["BlockDeviceMappings"]]
    assert len(snapshots) == 2
    assert ec2.describe_snapshots(SnapshotIds=snapshots)["Snapshots"][0]["Tags"][0]["Key"] == "s"
    assert ec2.describe_images(Filters=[{"Name": "block-device-mapping.snapshot-id",
                                         "Values": snapshots[:1]}])["Images"][0]["ImageId"] == made
    with pytest.raises(ClientError) as e:
        ec2.create_image(InstanceId=instance, Name="golden")
    assert code(e) == "InvalidAMIName.Duplicate"
    with pytest.raises(ClientError) as e:
        ec2.delete_snapshot(SnapshotId=snapshots[0])
    assert code(e) == "InvalidSnapshot.InUse"

    launched = ec2.run_instances(ImageId=made, MinCount=1, MaxCount=1)["Instances"][0]
    assert len(launched["BlockDeviceMappings"]) == 2

    ec2.create_tags(Resources=[made], Tags=[{"Key": "b", "Value": "3"}])
    tags = ec2.describe_tags(Filters=[{"Name": "resource-id", "Values": [made]}])["Tags"]
    assert {(t["Key"], t["ResourceType"]) for t in tags} == {("a", "image"), ("b", "image")}

    ec2.modify_image_attribute(ImageId=made, Description={"Value": "new"})
    assert ec2.describe_image_attribute(ImageId=made, Attribute="description")["Description"]["Value"] == "new"
    ec2.modify_image_attribute(ImageId=made, LaunchPermission={"Add": [{"Group": "all"}]})
    got = ec2.describe_image_attribute(ImageId=made, Attribute="launchPermission")
    assert got["LaunchPermissions"] == [{"Group": "all"}]
    ec2.modify_image_attribute(ImageId=made, Attribute="launchPermission", OperationType="remove",
                               UserGroups=["all"])
    assert ec2.describe_image_attribute(ImageId=made, Attribute="launchPermission")["LaunchPermissions"] == []

    ec2.enable_image_deprecation(ImageId=made, DeprecateAt="2020-01-01T00:00:00Z")
    assert ec2.describe_images(Owners=["self"])["Images"][0]["DeprecationTime"].startswith("2020")
    ec2.disable_image_deprecation(ImageId=made)

    registered = ec2.register_image(Name="from-snapshot", RootDeviceName="/dev/xvda", BlockDeviceMappings=[
        {"DeviceName": "/dev/xvda", "Ebs": {"SnapshotId": snapshots[0]}}])["ImageId"]
    mapping = ec2.describe_images(ImageIds=[registered])["Images"][0]["BlockDeviceMappings"][0]
    assert mapping["Ebs"]["VolumeSize"] == 8
    with pytest.raises(ClientError) as e:
        ec2.register_image(Name="rootless")
    assert code(e) == "InvalidBlockDeviceMapping"

    west = in_region(url, sb["access_key"], "eu-west-1")
    copy = west.copy_image(Name="copied", SourceImageId=made, SourceRegion="us-east-1")["ImageId"]
    assert len(west.describe_images(ImageIds=[copy])["Images"][0]["BlockDeviceMappings"]) == 2

    ec2.deregister_image(ImageId=registered)
    ec2.deregister_image(ImageId=made)
    with pytest.raises(ClientError) as e:
        ec2.deregister_image(ImageId=made)
    assert code(e) == "InvalidAMIID.NotFound"
    ec2.delete_snapshot(SnapshotId=snapshots[0])


@pytest.fixture(scope="module")
def enforcing():
    yield from start({"MCLE_IAM": "enforce"})


def test_iam_enforce(enforcing):
    admin = client(enforcing, "ec2")
    instance = admin.run_instances(ImageId="ami-12345678", MinCount=1, MaxCount=1)["Instances"][0]["InstanceId"]
    iam = client(enforcing, "iam")
    iam.create_user(UserName="u")
    key = iam.create_access_key(UserName="u")["AccessKey"]
    iam.put_user_policy(UserName="u", PolicyName="p", PolicyDocument=json.dumps({
        "Version": "2012-10-17", "Statement": [
            {"Effect": "Allow", "Action": ["ec2:CreateImage", "ec2:DescribeImages",
                                           "ssm:GetParameter"], "Resource": "*"}]}))
    user = client(enforcing, "ec2", key["AccessKeyId"], key["SecretAccessKey"])
    made = user.create_image(InstanceId=instance, Name="mine")["ImageId"]
    assert user.describe_images(Owners=["self"])["Images"][0]["ImageId"] == made
    for call, kwargs in [
            (user.deregister_image, {"ImageId": made}),
            (user.register_image, {"Name": "other"}),
            (user.copy_image, {"Name": "copy", "SourceImageId": made, "SourceRegion": "us-east-1"}),
            (user.modify_image_attribute, {"ImageId": made, "Description": {"Value": "x"}})]:
        with pytest.raises(ClientError) as e:
            call(**kwargs)
        assert code(e) in ("UnauthorizedOperation", "AccessDenied")
    ssm = client(enforcing, "ssm", key["AccessKeyId"], key["SecretAccessKey"])
    ssm.get_parameter(Name="/aws/service/ami-amazon-linux-latest/al2023-ami-kernel-default-x86_64")
    admin.deregister_image(ImageId=made)
