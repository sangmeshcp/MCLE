# verifies(L2): aws/ec2: CreateVolume, ModifyVolume, DescribeVolumesModifications, AttachVolume, DetachVolume, DeleteVolume
# verifies(L2): aws/ec2: ImportKeyPair, DescribeKeyPairs, DeleteKeyPair
import base64
import hashlib

import boto3
import pytest
from botocore.exceptions import ClientError

# A throwaway public key: a 2048-bit modulus of repeated bytes, not a usable key.
def ssh_rsa():
    def field(b):
        return len(b).to_bytes(4, "big") + b
    blob = field(b"ssh-rsa") + field(b"\x01\x00\x01") + field(b"\x00" + b"\xc3" * 256)
    return "ssh-rsa " + base64.b64encode(blob).decode() + " test@example"


@pytest.fixture
def ec2(sandbox):
    url, sb = sandbox
    return boto3.client("ec2", endpoint_url=url, region_name="us-east-1",
                        aws_access_key_id=sb["access_key"], aws_secret_access_key="x")


def code(call, **kwargs):
    with pytest.raises(ClientError) as e:
        call(**kwargs)
    return e.value.response["Error"]["Code"]


def test_volume_lifecycle(ec2):
    instance = ec2.run_instances(ImageId="ami-12345678", MinCount=1, MaxCount=1,
                                 Placement={"AvailabilityZone": "us-east-1a"})["Instances"][0]
    iid, zone = instance["InstanceId"], instance["Placement"]["AvailabilityZone"]
    vol = ec2.create_volume(AvailabilityZone=zone, Size=10, VolumeType="gp3",
                            TagSpecifications=[{"ResourceType": "volume", "Tags": [{"Key": "n", "Value": "data"}]}])
    vid = vol["VolumeId"]
    assert (vol["State"], vol["Iops"], vol["Throughput"]) == ("available", 3000, 125)
    assert [v["VolumeId"] for v in ec2.describe_volumes(Filters=[{"Name": "status", "Values": ["available"]}])["Volumes"]] == [vid]
    assert code(ec2.create_volume, AvailabilityZone=zone) == "MissingParameter"

    other = ec2.create_volume(AvailabilityZone=zone[:-1] + "b", Size=1)["VolumeId"]
    assert code(ec2.attach_volume, VolumeId=other, InstanceId=iid, Device="/dev/sdf") == "InvalidVolume.ZoneMismatch"
    assert ec2.attach_volume(VolumeId=vid, InstanceId=iid, Device="/dev/sdf")["State"] == "attached"
    assert code(ec2.attach_volume, VolumeId=vid, InstanceId=iid, Device="/dev/sdg") == "VolumeInUse"
    assert code(ec2.delete_volume, VolumeId=vid) == "VolumeInUse"
    found = ec2.describe_volumes(Filters=[{"Name": "attachment.instance-id", "Values": [iid]},
                                          {"Name": "attachment.device", "Values": ["/dev/sdf"]}])["Volumes"]
    assert [v["State"] for v in found] == ["in-use"]
    mapped = ec2.describe_instances(InstanceIds=[iid])["Reservations"][0]["Instances"][0]["BlockDeviceMappings"]
    assert [m["DeviceName"] for m in mapped] == ["/dev/xvda", "/dev/sdf"]
    root = mapped[0]["Ebs"]["VolumeId"]
    assert code(ec2.detach_volume, VolumeId=root) == "OperationNotPermitted"

    assert code(ec2.modify_volume, VolumeId=vid, Size=5) == "InvalidParameterValue"
    change = ec2.modify_volume(VolumeId=vid, Size=20, Iops=4000)["VolumeModification"]
    assert (change["OriginalSize"], change["TargetSize"], change["ModificationState"]) == (10, 20, "completed")
    assert ec2.describe_volumes_modifications(VolumeIds=[vid])["VolumesModifications"][0]["TargetIops"] == 4000
    assert ec2.describe_volumes(VolumeIds=[vid])["Volumes"][0]["Size"] == 20

    ec2.detach_volume(VolumeId=vid)
    assert ec2.describe_volumes(VolumeIds=[vid])["Volumes"][0]["State"] == "available"
    assert code(ec2.detach_volume, VolumeId=vid) == "IncorrectState"
    ec2.attach_volume(VolumeId=vid, InstanceId=iid, Device="/dev/sdf")
    # Terminating keeps an attached data volume and removes the root volume.
    ec2.terminate_instances(InstanceIds=[iid])
    assert ec2.describe_volumes(VolumeIds=[vid])["Volumes"][0]["State"] == "available"
    assert code(ec2.describe_volumes, VolumeIds=[root]) == "InvalidVolume.NotFound"
    ec2.delete_volume(VolumeId=vid)
    assert code(ec2.describe_volumes, VolumeIds=[vid]) == "InvalidVolume.NotFound"


def test_imported_key_pairs(ec2):
    key = ssh_rsa()
    made = ec2.import_key_pair(KeyName="deploy", PublicKeyMaterial=key.encode())
    assert made["KeyPairId"].startswith("key-") and made["KeyFingerprint"].count(":") == 15
    assert code(ec2.import_key_pair, KeyName="deploy", PublicKeyMaterial=key.encode()) == "InvalidKeyPair.Duplicate"
    assert code(ec2.import_key_pair, KeyName="bad", PublicKeyMaterial=b"nonsense") == "InvalidKey.Format"
    ed = base64.b64encode((11).to_bytes(4, "big") + b"ssh-ed25519" + (32).to_bytes(4, "big") + b"k" * 32)
    edk = ec2.import_key_pair(KeyName="ed", PublicKeyMaterial=b"ssh-ed25519 " + ed)
    assert edk["KeyFingerprint"] == base64.b64encode(hashlib.sha256(base64.b64decode(ed)).digest()).decode()

    listed = ec2.describe_key_pairs(KeyNames=["deploy"], IncludePublicKey=True)["KeyPairs"]
    assert [(k["KeyName"], k["KeyType"], k["PublicKey"]) for k in listed] == [("deploy", "rsa", key)]
    assert "PublicKey" not in ec2.describe_key_pairs(KeyNames=["deploy"])["KeyPairs"][0]
    ec2.create_tags(Resources=[made["KeyPairId"]], Tags=[{"Key": "a", "Value": "1"}])
    assert ec2.describe_key_pairs(Filters=[{"Name": "tag:a", "Values": ["1"]}])["KeyPairs"][0]["KeyName"] == "deploy"
    ec2.delete_key_pair(KeyName="deploy")
    assert code(ec2.describe_key_pairs, KeyNames=["deploy"]) == "InvalidKeyPair.NotFound"
    ec2.delete_key_pair(KeyName="deploy")
