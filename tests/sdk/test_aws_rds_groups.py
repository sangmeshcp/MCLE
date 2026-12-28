# verifies(L2): aws/rds: DescribeDBParameters, DescribeDBClusterParameters
# verifies(L2): aws/rds: CreateDBSubnetGroup, DescribeDBSubnetGroups, ModifyDBSubnetGroup, DeleteDBSubnetGroup
# verifies(L2): aws/rds: CreateDBParameterGroup, DescribeDBParameterGroups, ModifyDBParameterGroup, ResetDBParameterGroup, DeleteDBParameterGroup
# verifies(L2): aws/rds: CreateDBClusterParameterGroup, DescribeDBClusterParameterGroups, ModifyDBClusterParameterGroup, ResetDBClusterParameterGroup, DeleteDBClusterParameterGroup
# verifies(L2): aws/rds: DescribeDBEngineVersions
import boto3
import pytest
from botocore.exceptions import ClientError


@pytest.fixture
def rds(sandbox):
    url, sb = sandbox
    return boto3.client("rds", endpoint_url=url, region_name="us-east-1",
                        aws_access_key_id=sb["access_key"], aws_secret_access_key="x")


def code(call, **kw):
    with pytest.raises(ClientError) as e:
        call(**kw)
    return e.value.response["Error"]["Code"]


def test_subnet_groups(rds):
    g = rds.create_db_subnet_group(DBSubnetGroupName="app", DBSubnetGroupDescription="first",
                                   SubnetIds=["subnet-a", "subnet-b"], Tags=[{"Key": "env", "Value": "t"}])["DBSubnetGroup"]
    assert g["DBSubnetGroupName"] == "app" and g["DBSubnetGroupDescription"] == "first"
    assert g["SubnetGroupStatus"] == "Complete" and g["DBSubnetGroupArn"].endswith(":subgrp:app")
    assert sorted(s["SubnetIdentifier"] for s in g["Subnets"]) == ["subnet-a", "subnet-b"]
    assert code(rds.create_db_subnet_group, DBSubnetGroupName="app", DBSubnetGroupDescription="x",
                SubnetIds=["subnet-a", "subnet-b"]) == "DBSubnetGroupAlreadyExists"
    assert code(rds.create_db_subnet_group, DBSubnetGroupName="one", DBSubnetGroupDescription="x",
                SubnetIds=["subnet-a"]) == "DBSubnetGroupDoesNotCoverEnoughAZs"

    m = rds.modify_db_subnet_group(DBSubnetGroupName="app", DBSubnetGroupDescription="second",
                                   SubnetIds=["subnet-b", "subnet-c"])["DBSubnetGroup"]
    assert m["DBSubnetGroupDescription"] == "second"
    assert sorted(s["SubnetIdentifier"] for s in m["Subnets"]) == ["subnet-b", "subnet-c"]

    listed = rds.describe_db_subnet_groups()["DBSubnetGroups"]
    assert "app" in [x["DBSubnetGroupName"] for x in listed]
    one = rds.describe_db_subnet_groups(DBSubnetGroupName="app")["DBSubnetGroups"]
    assert [x["DBSubnetGroupDescription"] for x in one] == ["second"]
    assert code(rds.describe_db_subnet_groups, DBSubnetGroupName="nope") == "DBSubnetGroupNotFoundFault"

    rds.delete_db_subnet_group(DBSubnetGroupName="app")
    assert code(rds.describe_db_subnet_groups, DBSubnetGroupName="app") == "DBSubnetGroupNotFoundFault"
    assert code(rds.delete_db_subnet_group, DBSubnetGroupName="app") == "DBSubnetGroupNotFoundFault"


def test_parameter_groups(rds):
    g = rds.create_db_parameter_group(DBParameterGroupName="pg16", DBParameterGroupFamily="postgres16",
                                      Description="tuned")["DBParameterGroup"]
    assert g["DBParameterGroupName"] == "pg16" and g["DBParameterGroupFamily"] == "postgres16"
    assert g["Description"] == "tuned" and g["DBParameterGroupArn"].endswith(":pg:pg16")
    assert code(rds.create_db_parameter_group, DBParameterGroupName="pg16", DBParameterGroupFamily="postgres16",
                Description="x") == "DBParameterGroupAlreadyExists"

    names = [x["DBParameterGroupName"] for x in rds.describe_db_parameter_groups()["DBParameterGroups"]]
    assert "pg16" in names
    one = rds.describe_db_parameter_groups(DBParameterGroupName="pg16")["DBParameterGroups"]
    assert [x["Description"] for x in one] == ["tuned"]
    default = rds.describe_db_parameter_groups(DBParameterGroupName="default.postgres16")["DBParameterGroups"]
    assert default[0]["DBParameterGroupFamily"] == "postgres16"
    assert code(rds.describe_db_parameter_groups, DBParameterGroupName="nope") == "DBParameterGroupNotFound"

    out = rds.modify_db_parameter_group(DBParameterGroupName="pg16", Parameters=[
        {"ParameterName": "max_connections", "ParameterValue": "200", "ApplyMethod": "pending-reboot"},
        {"ParameterName": "work_mem", "ParameterValue": "8192", "ApplyMethod": "immediate"}])
    assert out["DBParameterGroupName"] == "pg16"
    params = {p["ParameterName"]: p for p in rds.describe_db_parameters(DBParameterGroupName="pg16", Source="user")["Parameters"]}
    assert params["max_connections"]["ParameterValue"] == "200"
    assert params["max_connections"]["ApplyMethod"] == "pending-reboot"
    assert params["work_mem"]["ParameterValue"] == "8192"

    rds.reset_db_parameter_group(DBParameterGroupName="pg16", Parameters=[
        {"ParameterName": "work_mem", "ApplyMethod": "immediate"}])
    names = [p["ParameterName"] for p in rds.describe_db_parameters(DBParameterGroupName="pg16", Source="user")["Parameters"]]
    assert names == ["max_connections"]
    rds.reset_db_parameter_group(DBParameterGroupName="pg16", ResetAllParameters=True)
    assert rds.describe_db_parameters(DBParameterGroupName="pg16", Source="user")["Parameters"] == []
    assert code(rds.modify_db_parameter_group, DBParameterGroupName="default.postgres16", Parameters=[
        {"ParameterName": "x", "ParameterValue": "1", "ApplyMethod": "immediate"}]) == "InvalidDBParameterGroupState"

    rds.delete_db_parameter_group(DBParameterGroupName="pg16")
    assert code(rds.describe_db_parameter_groups, DBParameterGroupName="pg16") == "DBParameterGroupNotFound"
    assert code(rds.delete_db_parameter_group, DBParameterGroupName="pg16") == "DBParameterGroupNotFound"


def test_cluster_parameter_groups(rds):
    g = rds.create_db_cluster_parameter_group(DBClusterParameterGroupName="aur", DBParameterGroupFamily="aurora-mysql8.0",
                                              Description="cluster")["DBClusterParameterGroup"]
    assert g["DBClusterParameterGroupName"] == "aur" and g["DBParameterGroupFamily"] == "aurora-mysql8.0"
    assert g["DBClusterParameterGroupArn"].endswith(":cluster-pg:aur")
    assert code(rds.create_db_cluster_parameter_group, DBClusterParameterGroupName="aur",
                DBParameterGroupFamily="aurora-mysql8.0", Description="x") == "DBParameterGroupAlreadyExists"

    names = [x["DBClusterParameterGroupName"] for x in rds.describe_db_cluster_parameter_groups()["DBClusterParameterGroups"]]
    assert "aur" in names
    one = rds.describe_db_cluster_parameter_groups(DBClusterParameterGroupName="aur")["DBClusterParameterGroups"]
    assert [x["Description"] for x in one] == ["cluster"]
    assert code(rds.describe_db_cluster_parameter_groups, DBClusterParameterGroupName="nope") == "DBParameterGroupNotFound"

    out = rds.modify_db_cluster_parameter_group(DBClusterParameterGroupName="aur", Parameters=[
        {"ParameterName": "binlog_format", "ParameterValue": "ROW", "ApplyMethod": "pending-reboot"}])
    assert out["DBClusterParameterGroupName"] == "aur"
    params = rds.describe_db_cluster_parameters(DBClusterParameterGroupName="aur", Source="user")["Parameters"]
    assert [(p["ParameterName"], p["ParameterValue"]) for p in params] == [("binlog_format", "ROW")]

    rds.reset_db_cluster_parameter_group(DBClusterParameterGroupName="aur", ResetAllParameters=True)
    assert rds.describe_db_cluster_parameters(DBClusterParameterGroupName="aur", Source="user")["Parameters"] == []

    rds.delete_db_cluster_parameter_group(DBClusterParameterGroupName="aur")
    assert code(rds.describe_db_cluster_parameter_groups, DBClusterParameterGroupName="aur") == "DBParameterGroupNotFound"


def test_engine_versions(rds):
    versions = rds.describe_db_engine_versions(Engine="postgres")["DBEngineVersions"]
    assert versions and all(v["Engine"] == "postgres" for v in versions)
    assert all(v["EngineVersion"] and v["DBParameterGroupFamily"].startswith("postgres") for v in versions)
    one = rds.describe_db_engine_versions(Engine="postgres", EngineVersion=versions[0]["EngineVersion"])["DBEngineVersions"]
    assert [v["EngineVersion"] for v in one] == [versions[0]["EngineVersion"]]
    mysql = rds.describe_db_engine_versions(Engine="aurora-mysql")["DBEngineVersions"]
    assert mysql and all(v["Engine"] == "aurora-mysql" for v in mysql)
