# verifies(L2): aws/elasticache: CreateCacheCluster, DescribeCacheClusters, ModifyCacheCluster, DeleteCacheCluster
# verifies(L2): aws/elasticache: CreateCacheParameterGroup, DescribeCacheParameterGroups, DescribeCacheParameters, ModifyCacheParameterGroup, ResetCacheParameterGroup, DeleteCacheParameterGroup
# verifies(L2): aws/elasticache: CreateCacheSubnetGroup, DescribeCacheSubnetGroups, ModifyCacheSubnetGroup, DeleteCacheSubnetGroup
# verifies(L2): aws/elasticache: CreateReplicationGroup, DescribeReplicationGroups, ModifyReplicationGroup, DeleteReplicationGroup, IncreaseReplicaCount, DecreaseReplicaCount
# verifies(L2): aws/elasticache: CreateServerlessCache, DescribeServerlessCaches, ModifyServerlessCache, DeleteServerlessCache
# verifies(L2): aws/elasticache: CreateUser, DescribeUsers, ModifyUser, DeleteUser, CreateUserGroup, DescribeUserGroups, ModifyUserGroup, DeleteUserGroup
# verifies(L2): aws/elasticache: DescribeCacheEngineVersions, AddTagsToResource, ListTagsForResource, RemoveTagsFromResource
import boto3
import pytest
from botocore.exceptions import ClientError


@pytest.fixture
def ec(sandbox):
    url, sb = sandbox
    return boto3.client("elasticache", endpoint_url=url, region_name="us-east-1",
                        aws_access_key_id=sb["access_key"], aws_secret_access_key="x")


def code(call, **kw):
    with pytest.raises(ClientError) as e:
        call(**kw)
    return e.value.response["Error"]["Code"]


def test_cache_cluster(ec):
    c = ec.create_cache_cluster(CacheClusterId="c1", Engine="redis", CacheNodeType="cache.t3.micro",
                                NumCacheNodes=1, Tags=[{"Key": "env", "Value": "t"}])["CacheCluster"]
    assert c["CacheClusterId"] == "c1" and c["Engine"] == "redis" and c["CacheClusterStatus"] == "available"
    assert code(ec.create_cache_cluster, CacheClusterId="c1", Engine="redis", CacheNodeType="cache.t3.micro",
                NumCacheNodes=1) == "CacheClusterAlreadyExists"
    assert [x["CacheClusterId"] for x in ec.describe_cache_clusters(CacheClusterId="c1")["CacheClusters"]] == ["c1"]
    assert code(ec.describe_cache_clusters, CacheClusterId="nope") == "CacheClusterNotFound"
    ec.modify_cache_cluster(CacheClusterId="c1", ApplyImmediately=True, SnapshotRetentionLimit=3)
    assert ec.describe_cache_clusters(CacheClusterId="c1")["CacheClusters"][0]["SnapshotRetentionLimit"] == 3

    arn = c["ARN"]
    ec.add_tags_to_resource(ResourceName=arn, Tags=[{"Key": "team", "Value": "x"}])
    tags = {t["Key"]: t["Value"] for t in ec.list_tags_for_resource(ResourceName=arn)["TagList"]}
    assert tags == {"env": "t", "team": "x"}
    ec.remove_tags_from_resource(ResourceName=arn, TagKeys=["env"])
    assert [t["Key"] for t in ec.list_tags_for_resource(ResourceName=arn)["TagList"]] == ["team"]

    ec.delete_cache_cluster(CacheClusterId="c1")
    assert code(ec.describe_cache_clusters, CacheClusterId="c1") == "CacheClusterNotFound"


def test_engine_versions(ec):
    versions = ec.describe_cache_engine_versions(Engine="redis")["CacheEngineVersions"]
    assert versions and all(v["Engine"] == "redis" for v in versions)


def test_parameter_and_subnet_groups(ec):
    ec.create_cache_parameter_group(CacheParameterGroupName="pg", CacheParameterGroupFamily="redis7", Description="d")
    assert [g["CacheParameterGroupName"] for g in ec.describe_cache_parameter_groups(CacheParameterGroupName="pg")["CacheParameterGroups"]] == ["pg"]
    assert ec.describe_cache_parameters(CacheParameterGroupName="pg")["Parameters"]
    ec.modify_cache_parameter_group(CacheParameterGroupName="pg",
                                    ParameterNameValues=[{"ParameterName": "maxmemory-policy", "ParameterValue": "allkeys-lru"}])
    params = {p["ParameterName"]: p.get("ParameterValue") for p in ec.describe_cache_parameters(CacheParameterGroupName="pg")["Parameters"]}
    assert params["maxmemory-policy"] == "allkeys-lru"
    ec.reset_cache_parameter_group(CacheParameterGroupName="pg", ParameterNameValues=[{"ParameterName": "maxmemory-policy"}])
    params = {p["ParameterName"]: p.get("ParameterValue") for p in ec.describe_cache_parameters(CacheParameterGroupName="pg")["Parameters"]}
    assert params["maxmemory-policy"] != "allkeys-lru"
    ec.delete_cache_parameter_group(CacheParameterGroupName="pg")
    assert code(ec.describe_cache_parameter_groups, CacheParameterGroupName="pg") == "CacheParameterGroupNotFound"

    ec.create_cache_subnet_group(CacheSubnetGroupName="sg", CacheSubnetGroupDescription="d", SubnetIds=["subnet-1"])
    assert ec.describe_cache_subnet_groups(CacheSubnetGroupName="sg")["CacheSubnetGroups"][0]["CacheSubnetGroupDescription"] == "d"
    ec.modify_cache_subnet_group(CacheSubnetGroupName="sg", CacheSubnetGroupDescription="e", SubnetIds=["subnet-1", "subnet-2"])
    got = ec.describe_cache_subnet_groups(CacheSubnetGroupName="sg")["CacheSubnetGroups"][0]
    assert got["CacheSubnetGroupDescription"] == "e" and len(got["Subnets"]) == 2
    ec.delete_cache_subnet_group(CacheSubnetGroupName="sg")
    assert code(ec.describe_cache_subnet_groups, CacheSubnetGroupName="sg") == "CacheSubnetGroupNotFoundFault"


def test_replication_group(ec):
    rg = ec.create_replication_group(ReplicationGroupId="rg", ReplicationGroupDescription="r", Engine="redis",
                                     CacheNodeType="cache.t3.micro", NumCacheClusters=2)["ReplicationGroup"]
    assert rg["ReplicationGroupId"] == "rg" and rg["Status"] == "available"
    assert [g["ReplicationGroupId"] for g in ec.describe_replication_groups(ReplicationGroupId="rg")["ReplicationGroups"]] == ["rg"]
    assert code(ec.describe_replication_groups, ReplicationGroupId="nope") == "ReplicationGroupNotFoundFault"
    ec.modify_replication_group(ReplicationGroupId="rg", ReplicationGroupDescription="changed", ApplyImmediately=True)
    assert ec.describe_replication_groups(ReplicationGroupId="rg")["ReplicationGroups"][0]["Description"] == "changed"

    ec.create_replication_group(ReplicationGroupId="cl", ReplicationGroupDescription="c", Engine="redis",
                                CacheNodeType="cache.t3.micro", NumNodeGroups=1, ReplicasPerNodeGroup=1)
    up = ec.increase_replica_count(ReplicationGroupId="cl", NewReplicaCount=2, ApplyImmediately=True)["ReplicationGroup"]
    assert len(up["MemberClusters"]) == 3
    down = ec.decrease_replica_count(ReplicationGroupId="cl", NewReplicaCount=1, ApplyImmediately=True)["ReplicationGroup"]
    assert len(down["MemberClusters"]) == 2

    ec.delete_replication_group(ReplicationGroupId="rg")
    assert code(ec.describe_replication_groups, ReplicationGroupId="rg") == "ReplicationGroupNotFoundFault"


def test_serverless_cache(ec):
    s = ec.create_serverless_cache(ServerlessCacheName="sc", Engine="redis")["ServerlessCache"]
    assert s["ServerlessCacheName"] == "sc" and s["Status"] == "available"
    assert [x["ServerlessCacheName"] for x in ec.describe_serverless_caches(ServerlessCacheName="sc")["ServerlessCaches"]] == ["sc"]
    ec.modify_serverless_cache(ServerlessCacheName="sc", Description="changed")
    assert ec.describe_serverless_caches(ServerlessCacheName="sc")["ServerlessCaches"][0]["Description"] == "changed"
    ec.delete_serverless_cache(ServerlessCacheName="sc")
    assert code(ec.describe_serverless_caches, ServerlessCacheName="sc") == "ServerlessCacheNotFoundFault"


def test_users_and_groups(ec):
    ec.create_user(UserId="u1", UserName="u1", Engine="redis", AccessString="on ~* +@all", NoPasswordRequired=True)
    assert ec.describe_users(UserId="u1")["Users"][0]["UserName"] == "u1"
    assert ec.modify_user(UserId="u1", AccessString="off")["AccessString"] == "off"
    ec.create_user_group(UserGroupId="g1", Engine="redis", UserIds=["default"])
    assert ec.describe_user_groups(UserGroupId="g1")["UserGroups"][0]["UserGroupId"] == "g1"
    ec.modify_user_group(UserGroupId="g1", UserIdsToAdd=["u1"])
    assert sorted(ec.describe_user_groups(UserGroupId="g1")["UserGroups"][0]["UserIds"]) == ["default", "u1"]
    ec.delete_user_group(UserGroupId="g1")
    assert code(ec.describe_user_groups, UserGroupId="g1") == "UserGroupNotFound"
    ec.delete_user(UserId="u1")
    assert code(ec.describe_users, UserId="u1") == "UserNotFound"
