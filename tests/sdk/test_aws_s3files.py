# verifies(L2): aws/s3files: CreateFileSystem, GetFileSystem, ListFileSystems, DeleteFileSystem
# verifies(L2): aws/s3files: CreateMountTarget, GetMountTarget, ListMountTargets, UpdateMountTarget, DeleteMountTarget
# verifies(L2): aws/s3files: CreateAccessPoint, GetAccessPoint, ListAccessPoints, DeleteAccessPoint
# verifies(L2): aws/s3files: PutFileSystemPolicy, GetFileSystemPolicy, DeleteFileSystemPolicy
# verifies(L2): aws/s3files: PutSynchronizationConfiguration, GetSynchronizationConfiguration
# verifies(L2): aws/s3files: TagResource, UntagResource, ListTagsForResource
"""S3 Files records over boto3."""
import json

import pytest
from botocore.exceptions import ClientError

from test_aws_iam_resources import client


def code(call, **kwargs):
    with pytest.raises(ClientError) as e:
        call(**kwargs)
    return e.value.response["Error"]["Code"]


def test_file_systems(mcle):
    files, ec2, s3, iam = (client(mcle, n) for n in ("s3files", "ec2", "s3", "iam"))
    trust = {"Version": "2012-10-17", "Statement": [{"Effect": "Allow", "Action": "sts:AssumeRole",
             "Principal": {"Service": "elasticfilesystem.amazonaws.com"}}]}
    role = iam.create_role(RoleName="files", AssumeRolePolicyDocument=json.dumps(trust))["Role"]["Arn"]
    assert code(files.create_file_system, bucket="arn:aws:s3:::nothing-here", roleArn=role) == "ResourceNotFoundException"
    s3.create_bucket(Bucket="files-data")
    made = files.create_file_system(bucket="arn:aws:s3:::files-data", roleArn=role,
                                    tags=[{"key": "Name", "value": "shared"}])
    fs = made["fileSystemId"]
    assert made["status"] == "available" and made["name"] == "shared"
    assert files.get_file_system(fileSystemId=fs)["bucket"] == "arn:aws:s3:::files-data"
    assert [f["fileSystemId"] for f in files.list_file_systems()["fileSystems"]] == [fs]

    vpc = ec2.create_vpc(CidrBlock="10.30.0.0/16")["Vpc"]["VpcId"]
    subnet = ec2.create_subnet(VpcId=vpc, CidrBlock="10.30.0.0/24")["Subnet"]["SubnetId"]
    mount = files.create_mount_target(fileSystemId=fs, subnetId=subnet)["mountTargetId"]
    assert code(files.create_mount_target, fileSystemId=fs, subnetId=subnet) == "ConflictException"
    files.update_mount_target(mountTargetId=mount, securityGroups=["sg-0123456789abcdef0"])
    assert files.get_mount_target(mountTargetId=mount)["securityGroups"] == ["sg-0123456789abcdef0"]
    assert len(files.list_mount_targets(fileSystemId=fs)["mountTargets"]) == 1

    point = files.create_access_point(fileSystemId=fs, posixUser={"uid": 1, "gid": 1})["accessPointId"]
    assert files.get_access_point(accessPointId=point)["posixUser"]["uid"] == 1
    assert len(files.list_access_points(fileSystemId=fs)["accessPoints"]) == 1

    policy = json.dumps({"Version": "2012-10-17", "Statement": []})
    files.put_file_system_policy(fileSystemId=fs, policy=policy)
    assert files.get_file_system_policy(fileSystemId=fs)["policy"] == policy
    files.delete_file_system_policy(fileSystemId=fs)
    rules = dict(importDataRules=[{"prefix": "", "trigger": "ON_FILE_ACCESS", "sizeLessThan": 1024}],
                 expirationDataRules=[{"daysAfterLastAccess": 7}])
    files.put_synchronization_configuration(fileSystemId=fs, **rules)
    version = files.get_synchronization_configuration(fileSystemId=fs)["latestVersionNumber"]
    assert code(files.put_synchronization_configuration, fileSystemId=fs,
                latestVersionNumber=version + 1, **rules) == "ConflictException"

    files.tag_resource(resourceId=point, tags=[{"key": "a", "value": "1"}])
    assert files.list_tags_for_resource(resourceId=point)["tags"] == [{"key": "a", "value": "1"}]
    files.untag_resource(resourceId=point, tagKeys=["a"])
    assert files.list_tags_for_resource(resourceId=point)["tags"] == []

    assert code(files.delete_file_system, fileSystemId=fs) == "ConflictException"
    files.delete_access_point(accessPointId=point)
    files.delete_mount_target(mountTargetId=mount)
    files.delete_file_system(fileSystemId=fs)
    assert code(files.get_file_system, fileSystemId=fs) == "ResourceNotFoundException"
