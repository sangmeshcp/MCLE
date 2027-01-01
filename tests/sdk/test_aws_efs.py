# verifies(L2): aws/efs: CreateFileSystem, DescribeFileSystems, UpdateFileSystem, DeleteFileSystem
# verifies(L2): aws/efs: UpdateFileSystemProtection, PutFileSystemPolicy, DescribeFileSystemPolicy
# verifies(L2): aws/efs: DeleteFileSystemPolicy, PutLifecycleConfiguration, DescribeLifecycleConfiguration
# verifies(L2): aws/efs: PutBackupPolicy, DescribeBackupPolicy, TagResource, UntagResource, ListTagsForResource
# verifies(L2): aws/efs: CreateMountTarget, DescribeMountTargets, DeleteMountTarget
# verifies(L2): aws/efs: DescribeMountTargetSecurityGroups, ModifyMountTargetSecurityGroups
# verifies(L2): aws/efs: CreateAccessPoint, DescribeAccessPoints, DeleteAccessPoint
# verifies(L2): aws/efs: CreateReplicationConfiguration, DescribeReplicationConfigurations
# verifies(L2): aws/efs: DeleteReplicationConfiguration
import json

import boto3
import pytest
from botocore.config import Config
from botocore.exceptions import ClientError


def client(sandbox, name, region="us-east-1"):
    url, sb = sandbox
    return boto3.client(name, endpoint_url=url, region_name=region, aws_access_key_id=sb["access_key"],
                        aws_secret_access_key="x", config=Config(retries={"max_attempts": 1}))


def error_of(call, **kwargs):
    with pytest.raises(ClientError) as e:
        call(**kwargs)
    return e.value.response["Error"]["Code"]


def test_file_systems_and_settings(sandbox):
    efs = client(sandbox, "efs")
    made = efs.create_file_system(CreationToken="t", Tags=[{"Key": "Name", "Value": "data"}])
    fs = made["FileSystemId"]
    assert made["LifeCycleState"] == "available" and made["Name"] == "data"
    assert error_of(efs.create_file_system, CreationToken="t") == "FileSystemAlreadyExists"
    assert efs.describe_file_systems(CreationToken="t")["FileSystems"][0]["FileSystemId"] == fs
    assert error_of(efs.describe_file_systems, FileSystemId="fs-00000000") == "FileSystemNotFound"
    assert error_of(efs.update_file_system, FileSystemId=fs, ThroughputMode="provisioned") == "BadRequest"
    got = efs.update_file_system(FileSystemId=fs, ThroughputMode="provisioned", ProvisionedThroughputInMibps=5)
    assert got["ProvisionedThroughputInMibps"] == 5
    assert efs.update_file_system_protection(
        FileSystemId=fs, ReplicationOverwriteProtection="DISABLED")["ReplicationOverwriteProtection"] == "DISABLED"

    assert error_of(efs.describe_file_system_policy, FileSystemId=fs) == "PolicyNotFound"
    policy = json.dumps({"Version": "2012-10-17", "Statement": []})
    efs.put_file_system_policy(FileSystemId=fs, Policy=policy)
    assert efs.describe_file_system_policy(FileSystemId=fs)["Policy"] == policy
    efs.delete_file_system_policy(FileSystemId=fs)
    efs.put_lifecycle_configuration(FileSystemId=fs, LifecyclePolicies=[{"TransitionToIA": "AFTER_30_DAYS"}])
    assert efs.describe_lifecycle_configuration(
        FileSystemId=fs)["LifecyclePolicies"] == [{"TransitionToIA": "AFTER_30_DAYS"}]
    assert error_of(efs.describe_backup_policy, FileSystemId=fs) == "PolicyNotFound"
    efs.put_backup_policy(FileSystemId=fs, BackupPolicy={"Status": "ENABLED"})
    assert efs.describe_backup_policy(FileSystemId=fs)["BackupPolicy"]["Status"] == "ENABLED"

    efs.tag_resource(ResourceId=fs, Tags=[{"Key": "a", "Value": "1"}, {"Key": "b", "Value": "2"}])
    efs.untag_resource(ResourceId=fs, TagKeys=["a", "Name"])
    assert efs.list_tags_for_resource(ResourceId=fs)["Tags"] == [{"Key": "b", "Value": "2"}]
    efs.delete_file_system(FileSystemId=fs)
    assert efs.describe_file_systems()["FileSystems"] == []


def test_mount_targets_and_access_points(sandbox):
    efs, ec2 = client(sandbox, "efs"), client(sandbox, "ec2")
    vpc = ec2.create_vpc(CidrBlock="10.2.0.0/16")["Vpc"]["VpcId"]
    subnet = ec2.create_subnet(VpcId=vpc, CidrBlock="10.2.1.0/24",
                               AvailabilityZone="us-east-1a")["Subnet"]["SubnetId"]
    group = ec2.create_security_group(GroupName="nfs", Description="nfs", VpcId=vpc)["GroupId"]
    fs = efs.create_file_system(CreationToken="m")["FileSystemId"]
    assert error_of(efs.create_mount_target, FileSystemId=fs, SubnetId="subnet-0000000000000000") == "SubnetNotFound"
    mount = efs.create_mount_target(FileSystemId=fs, SubnetId=subnet, SecurityGroups=[group])
    mt = mount["MountTargetId"]
    assert mount["VpcId"] == vpc and mount["IpAddress"].startswith("10.2.1.")
    eni = ec2.describe_network_interfaces(NetworkInterfaceIds=[mount["NetworkInterfaceId"]])["NetworkInterfaces"][0]
    assert eni["PrivateIpAddress"] == mount["IpAddress"]
    assert error_of(efs.create_mount_target, FileSystemId=fs, SubnetId=subnet) == "MountTargetConflict"
    assert efs.describe_mount_target_security_groups(MountTargetId=mt)["SecurityGroups"] == [group]
    other = ec2.create_security_group(GroupName="nfs2", Description="nfs", VpcId=vpc)["GroupId"]
    efs.modify_mount_target_security_groups(MountTargetId=mt, SecurityGroups=[other])
    assert efs.describe_mount_target_security_groups(MountTargetId=mt)["SecurityGroups"] == [other]
    assert efs.describe_mount_targets(FileSystemId=fs)["MountTargets"][0]["MountTargetId"] == mt
    assert error_of(efs.delete_file_system, FileSystemId=fs) == "FileSystemInUse"

    ap = efs.create_access_point(ClientToken="c", FileSystemId=fs, PosixUser={"Uid": 1000, "Gid": 1000},
                                 RootDirectory={"Path": "/app"}, Tags=[{"Key": "Name", "Value": "app"}])
    assert ap["Name"] == "app" and ap["RootDirectory"]["Path"] == "/app"
    assert error_of(efs.create_access_point, ClientToken="c", FileSystemId=fs) == "AccessPointAlreadyExists"
    assert efs.describe_access_points(FileSystemId=fs)["AccessPoints"][0]["AccessPointId"] == ap["AccessPointId"]
    efs.delete_access_point(AccessPointId=ap["AccessPointId"])
    assert error_of(efs.describe_access_points, AccessPointId=ap["AccessPointId"]) == "AccessPointNotFound"

    efs.delete_mount_target(MountTargetId=mt)
    assert error_of(ec2.describe_network_interfaces,
                    NetworkInterfaceIds=[mount["NetworkInterfaceId"]]) == "InvalidNetworkInterfaceID.NotFound"
    efs.delete_file_system(FileSystemId=fs)


def test_replication(sandbox):
    efs, there = client(sandbox, "efs"), client(sandbox, "efs", "us-west-2")
    fs = efs.create_file_system(CreationToken="r")["FileSystemId"]
    made = efs.create_replication_configuration(SourceFileSystemId=fs, Destinations=[{"Region": "us-west-2"}])
    copy = made["Destinations"][0]["FileSystemId"]
    assert "LastReplicatedTimestamp" not in made["Destinations"][0]
    got = there.describe_file_systems(FileSystemId=copy)["FileSystems"][0]
    assert got["FileSystemProtection"]["ReplicationOverwriteProtection"] == "REPLICATING"
    described = efs.describe_replication_configurations(FileSystemId=fs)["Replications"][0]
    assert described["Destinations"][0]["FileSystemId"] == copy
    assert error_of(efs.delete_file_system, FileSystemId=fs) == "BadRequest"
    efs.delete_replication_configuration(SourceFileSystemId=fs)
    assert error_of(efs.describe_replication_configurations, FileSystemId=fs) == "ReplicationNotFound"
    got = there.describe_file_systems(FileSystemId=copy)["FileSystems"][0]
    assert got["FileSystemProtection"]["ReplicationOverwriteProtection"] == "ENABLED"
