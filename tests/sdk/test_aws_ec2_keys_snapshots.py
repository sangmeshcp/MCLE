# verifies(L2): aws/ec2: CreateKeyPair, CreateSnapshot, DescribeSnapshots, DeleteSnapshot
import base64
import hashlib
import json

import pytest
from botocore.exceptions import ClientError
from cryptography.hazmat.primitives import serialization

from conftest import start
from test_aws_cloudformation import client, code


def test_create_key_pair(sandbox):
    url, sb = sandbox
    ec2 = client(url, "ec2", sb["access_key"])
    made = ec2.create_key_pair(KeyName="rsa", TagSpecifications=[
        {"ResourceType": "key-pair", "Tags": [{"Key": "a", "Value": "1"}]}])
    assert made["KeyMaterial"].startswith("-----BEGIN RSA PRIVATE KEY-----")
    key = serialization.load_pem_private_key(made["KeyMaterial"].encode(), password=None)
    assert key.key_size == 2048
    der = key.private_bytes(serialization.Encoding.DER, serialization.PrivateFormat.PKCS8,
                            serialization.NoEncryption())
    assert made["KeyFingerprint"].replace(":", "") == hashlib.sha1(der).hexdigest()
    public = key.public_key().public_bytes(serialization.Encoding.OpenSSH, serialization.PublicFormat.OpenSSH)
    shown = ec2.describe_key_pairs(KeyNames=["rsa"], IncludePublicKey=True)["KeyPairs"][0]
    assert shown["PublicKey"] == public.decode() and shown["KeyType"] == "rsa"

    ed = ec2.create_key_pair(KeyName="ed", KeyType="ed25519")
    loaded = serialization.load_ssh_private_key(ed["KeyMaterial"].encode(), password=None)
    public = loaded.public_key().public_bytes(serialization.Encoding.OpenSSH, serialization.PublicFormat.OpenSSH)
    blob = base64.b64decode(public.split()[1])
    assert ed["KeyFingerprint"] == base64.b64encode(hashlib.sha256(blob).digest()).decode()

    for kw, error in [(dict(KeyName="rsa"), "InvalidKeyPair.Duplicate"),
                      (dict(KeyName="p", KeyFormat="ppk"), "InvalidParameterValue"),
                      (dict(KeyName="p", KeyType="dsa"), "InvalidParameterValue")]:
        with pytest.raises(ClientError) as e:
            ec2.create_key_pair(**kw)
        assert code(e) == error


def test_launch_with_key_and_block_devices_and_snapshots(sandbox):
    url, sb = sandbox
    ec2 = client(url, "ec2", sb["access_key"])
    with pytest.raises(ClientError) as e:
        ec2.run_instances(ImageId="ami-1", MinCount=1, MaxCount=1, KeyName="nope")
    assert code(e) == "InvalidKeyPair.NotFound"
    ec2.create_key_pair(KeyName="k")

    volume = ec2.create_volume(AvailabilityZone="us-east-1a", Size=20, Encrypted=True)["VolumeId"]
    snap = ec2.create_snapshot(VolumeId=volume, Description="d", TagSpecifications=[
        {"ResourceType": "snapshot", "Tags": [{"Key": "n", "Value": "s"}]}])
    assert snap["State"] == "completed" and snap["VolumeSize"] == 20 and snap["Encrypted"]
    sid = snap["SnapshotId"]
    assert ec2.describe_snapshots(OwnerIds=["self"])["Snapshots"][0]["SnapshotId"] == sid
    assert ec2.describe_snapshots(Filters=[{"Name": "tag:n", "Values": ["s"]}])["Snapshots"]
    assert ec2.describe_snapshots(OwnerIds=["111111111111"])["Snapshots"] == []
    ec2.get_waiter("snapshot_completed").wait(SnapshotIds=[sid])

    restored = ec2.create_volume(AvailabilityZone="us-east-1a", SnapshotId=sid)
    assert restored["Size"] == 20 and restored["SnapshotId"] == sid and restored["Encrypted"]
    with pytest.raises(ClientError) as e:
        ec2.create_volume(AvailabilityZone="us-east-1a", SnapshotId=sid, Size=5)
    assert code(e) == "InvalidParameterValue"

    run = ec2.run_instances(ImageId="ami-1", MinCount=1, MaxCount=1, KeyName="k", BlockDeviceMappings=[
        {"DeviceName": "/dev/xvda", "Ebs": {"VolumeSize": 30}},
        {"DeviceName": "/dev/sdf", "Ebs": {"SnapshotId": sid, "VolumeType": "io1", "Iops": 100}},
        {"DeviceName": "/dev/sdg", "Ebs": {"VolumeSize": 1, "DeleteOnTermination": True}}])
    instance = run["Instances"][0]
    ids = {m["DeviceName"]: m["Ebs"]["VolumeId"] for m in instance["BlockDeviceMappings"]}
    volumes = {v["VolumeId"]: v for v in ec2.describe_volumes(VolumeIds=list(ids.values()))["Volumes"]}
    assert volumes[ids["/dev/xvda"]]["Size"] == 30
    assert volumes[ids["/dev/sdf"]]["SnapshotId"] == sid and volumes[ids["/dev/sdf"]]["Iops"] == 100
    ec2.terminate_instances(InstanceIds=[instance["InstanceId"]])
    left = {v["VolumeId"] for v in ec2.describe_volumes()["Volumes"]}
    assert ids["/dev/sdf"] in left and ids["/dev/xvda"] not in left and ids["/dev/sdg"] not in left

    ec2.delete_snapshot(SnapshotId=sid)
    with pytest.raises(ClientError) as e:
        ec2.describe_snapshots(SnapshotIds=[sid])
    assert code(e) == "InvalidSnapshot.NotFound"


@pytest.fixture(scope="module")
def enforcing():
    yield from start({"MCLE_IAM": "enforce"})


def test_iam_enforce(enforcing):
    iam = client(enforcing, "iam")
    iam.create_user(UserName="ops")
    key = iam.create_access_key(UserName="ops")["AccessKey"]
    iam.put_user_policy(UserName="ops", PolicyName="p", PolicyDocument=json.dumps({
        "Version": "2012-10-17", "Statement": [
            {"Effect": "Allow", "Action": ["ec2:CreateKeyPair", "ec2:CreateVolume", "ec2:CreateSnapshot"],
             "Resource": "*"}]}))
    ec2 = client(enforcing, "ec2", key["AccessKeyId"], key["SecretAccessKey"])
    ec2.create_key_pair(KeyName="mine")
    volume = ec2.create_volume(AvailabilityZone="us-east-1a", Size=1)["VolumeId"]
    sid = ec2.create_snapshot(VolumeId=volume)["SnapshotId"]
    with pytest.raises(ClientError) as e:
        ec2.delete_snapshot(SnapshotId=sid)
    assert code(e) in ("AccessDenied", "UnauthorizedOperation")
