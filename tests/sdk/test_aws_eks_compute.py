# verifies(L2): aws/eks: CreateNodegroup, DescribeNodegroup, ListNodegroups, DeleteNodegroup, UpdateNodegroupConfig, UpdateNodegroupVersion
# verifies(L2): aws/eks: CreateFargateProfile, DescribeFargateProfile, ListFargateProfiles, DeleteFargateProfile
import boto3
import pytest
from botocore.exceptions import ClientError

ROLE = "arn:aws:iam::000000000000:role/eks-node"


@pytest.fixture
def eks(sandbox):
    url, sb = sandbox
    client = boto3.client("eks", endpoint_url=url, region_name="us-east-1",
                          aws_access_key_id=sb["access_key"], aws_secret_access_key="x")
    client.create_cluster(name="c1", roleArn=ROLE, resourcesVpcConfig={"subnetIds": ["subnet-1"]})
    return client


def code(call, **kw):
    with pytest.raises(ClientError) as e:
        call(**kw)
    return e.value.response["Error"]["Code"]


def test_nodegroup_lifecycle(eks):
    n = eks.create_nodegroup(clusterName="c1", nodegroupName="ng", nodeRole=ROLE, subnets=["subnet-1"],
                             scalingConfig={"minSize": 1, "maxSize": 3, "desiredSize": 2},
                             labels={"tier": "web"}, tags={"env": "t"})["nodegroup"]
    assert n["nodegroupName"] == "ng" and n["status"] == "ACTIVE" and n["nodeRole"] == ROLE
    assert n["scalingConfig"] == {"minSize": 1, "maxSize": 3, "desiredSize": 2}
    assert n["labels"] == {"tier": "web"} and n["instanceTypes"] == ["t3.medium"]
    assert code(eks.create_nodegroup, clusterName="c1", nodegroupName="ng", nodeRole=ROLE,
                subnets=["subnet-1"]) == "ResourceInUseException"
    eks.create_nodegroup(clusterName="c1", nodegroupName="ng2", nodeRole=ROLE, subnets=["subnet-1"])
    assert sorted(eks.list_nodegroups(clusterName="c1")["nodegroups"]) == ["ng", "ng2"]

    u = eks.update_nodegroup_config(clusterName="c1", nodegroupName="ng",
                                    scalingConfig={"desiredSize": 3},
                                    labels={"addOrUpdateLabels": {"zone": "a"}, "removeLabels": ["tier"]},
                                    taints={"addOrUpdateTaints": [{"key": "k", "value": "v", "effect": "NO_SCHEDULE"}]})["update"]
    assert u["type"] == "ConfigUpdate"
    got = eks.describe_nodegroup(clusterName="c1", nodegroupName="ng")["nodegroup"]
    assert got["scalingConfig"]["desiredSize"] == 3 and got["scalingConfig"]["maxSize"] == 3
    assert got["labels"] == {"zone": "a"}
    assert got["taints"] == [{"key": "k", "value": "v", "effect": "NO_SCHEDULE"}]

    v = eks.update_nodegroup_version(clusterName="c1", nodegroupName="ng", version="1.33")["update"]
    assert v["type"] == "VersionUpdate"
    assert eks.describe_nodegroup(clusterName="c1", nodegroupName="ng")["nodegroup"]["version"] == "1.33"
    ids = eks.list_updates(name="c1", nodegroupName="ng")["updateIds"]
    assert sorted(ids) == sorted([u["id"], v["id"]])

    assert eks.delete_nodegroup(clusterName="c1", nodegroupName="ng")["nodegroup"]["status"] == "DELETING"
    assert code(eks.describe_nodegroup, clusterName="c1", nodegroupName="ng") == "ResourceNotFoundException"
    assert eks.list_nodegroups(clusterName="c1")["nodegroups"] == ["ng2"]
    assert code(eks.delete_cluster, name="c1") == "ResourceInUseException"


def test_fargate_profile_lifecycle(eks):
    p = eks.create_fargate_profile(fargateProfileName="fp", clusterName="c1", podExecutionRoleArn=ROLE,
                                   subnets=["subnet-1"], selectors=[{"namespace": "default"}])["fargateProfile"]
    assert p["fargateProfileName"] == "fp" and p["status"] == "ACTIVE"
    assert p["selectors"] == [{"namespace": "default"}] and p["podExecutionRoleArn"] == ROLE
    assert eks.describe_fargate_profile(clusterName="c1", fargateProfileName="fp")["fargateProfile"]["subnets"] == ["subnet-1"]
    assert eks.list_fargate_profiles(clusterName="c1")["fargateProfileNames"] == ["fp"]
    assert eks.delete_fargate_profile(clusterName="c1", fargateProfileName="fp")["fargateProfile"]["status"] == "DELETING"
    assert code(eks.describe_fargate_profile, clusterName="c1", fargateProfileName="fp") == "ResourceNotFoundException"
    assert eks.list_fargate_profiles(clusterName="c1")["fargateProfileNames"] == []
