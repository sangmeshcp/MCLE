# verifies(L2): aws/dms: CreateReplicationSubnetGroup, DescribeReplicationSubnetGroups
# verifies(L2): aws/dms: ModifyReplicationSubnetGroup, DeleteReplicationSubnetGroup, CreateReplicationInstance
# verifies(L2): aws/dms: DescribeReplicationInstances, ModifyReplicationInstance, DeleteReplicationInstance
# verifies(L2): aws/dms: CreateEndpoint, DescribeEndpoints, ModifyEndpoint, DeleteEndpoint
# verifies(L2): aws/dms: CreateReplicationTask, DescribeReplicationTasks, ModifyReplicationTask
# verifies(L2): aws/dms: DeleteReplicationTask, CreateReplicationConfig, DescribeReplicationConfigs
# verifies(L2): aws/dms: ModifyReplicationConfig, DeleteReplicationConfig, DescribeReplications
# verifies(L2): aws/dms: DescribeTableStatistics, DescribeReplicationTableStatistics, DescribeConnections
# verifies(L2): aws/dms: AddTagsToResource, ListTagsForResource, RemoveTagsFromResource
"""Database Migration Service records over boto3."""
import json

import pytest
from botocore.exceptions import ClientError

from test_aws_iam_resources import client

MAPPINGS = json.dumps({"rules": []})


def fails(code, call, **kwargs):
    with pytest.raises(ClientError) as e:
        call(**kwargs)
    assert e.value.response["Error"]["Code"] == code


def test_records(mcle):
    dms, ec2 = client(mcle, "dms"), client(mcle, "ec2")
    vpc = ec2.create_vpc(CidrBlock="10.9.0.0/16")["Vpc"]["VpcId"]
    subnets = [ec2.create_subnet(VpcId=vpc, CidrBlock=f"10.9.{i}.0/24", AvailabilityZone=f"us-east-1{z}")
               ["Subnet"]["SubnetId"] for i, z in enumerate("ab")]
    fails("ReplicationSubnetGroupDoesNotCoverEnoughAZs", dms.create_replication_subnet_group,
          ReplicationSubnetGroupIdentifier="one", ReplicationSubnetGroupDescription="d", SubnetIds=subnets[:1])
    group = dms.create_replication_subnet_group(
        ReplicationSubnetGroupIdentifier="net", ReplicationSubnetGroupDescription="d",
        SubnetIds=subnets)["ReplicationSubnetGroup"]
    assert group["VpcId"] == vpc
    dms.modify_replication_subnet_group(ReplicationSubnetGroupIdentifier="net",
                                        ReplicationSubnetGroupDescription="e", SubnetIds=subnets)
    assert dms.describe_replication_subnet_groups()["ReplicationSubnetGroups"][0][
        "ReplicationSubnetGroupDescription"] == "e"

    instance = dms.create_replication_instance(
        ReplicationInstanceIdentifier="Mover", ReplicationInstanceClass="dms.t3.micro",
        ReplicationSubnetGroupIdentifier="net", Tags=[{"Key": "a", "Value": "1"}])["ReplicationInstance"]
    assert instance["ReplicationInstanceIdentifier"] == "mover"
    arn = instance["ReplicationInstanceArn"]
    dms.modify_replication_instance(ReplicationInstanceArn=arn, AllocatedStorage=100)
    found = dms.describe_replication_instances(Filters=[{"Name": "replication-instance-id", "Values": ["mover"]}])
    assert found["ReplicationInstances"][0]["AllocatedStorage"] == 100

    endpoints = {}
    for kind in ("source", "target"):
        made = dms.create_endpoint(EndpointIdentifier=kind, EndpointType=kind, EngineName="mysql",
                                   Username="u", Password="secret-password", ServerName="db", Port=3306)["Endpoint"]
        assert "Password" not in made
        endpoints[kind] = made["EndpointArn"]
    dms.modify_endpoint(EndpointArn=endpoints["source"], ServerName="db2")
    assert len(dms.describe_endpoints()["Endpoints"]) == 2
    pair = {"SourceEndpointArn": endpoints["source"], "TargetEndpointArn": endpoints["target"]}

    task = dms.create_replication_task(ReplicationTaskIdentifier="copy", ReplicationInstanceArn=arn,
                                       MigrationType="full-load", TableMappings=MAPPINGS, **pair)["ReplicationTask"]
    assert task["Status"] == "ready"
    task_arn = task["ReplicationTaskArn"]
    dms.modify_replication_task(ReplicationTaskArn=task_arn, MigrationType="cdc")
    assert dms.describe_replication_tasks()["ReplicationTasks"][0]["MigrationType"] == "cdc"
    assert dms.describe_table_statistics(ReplicationTaskArn=task_arn)["TableStatistics"] == []
    assert dms.describe_connections()["Connections"] == []
    fails("InvalidResourceStateFault", dms.delete_replication_instance, ReplicationInstanceArn=arn)
    fails("InvalidResourceStateFault", dms.delete_endpoint, EndpointArn=endpoints["source"])

    config = dms.create_replication_config(
        ReplicationConfigIdentifier="serverless", ReplicationType="full-load", TableMappings=MAPPINGS,
        ComputeConfig={"MaxCapacityUnits": 4}, **pair)["ReplicationConfig"]
    config_arn = config["ReplicationConfigArn"]
    dms.modify_replication_config(ReplicationConfigArn=config_arn, ReplicationType="cdc")
    assert dms.describe_replication_configs()["ReplicationConfigs"][0]["ReplicationType"] == "cdc"
    assert dms.describe_replications()["Replications"][0]["Status"] == "created"
    assert dms.describe_replication_table_statistics(
        ReplicationConfigArn=config_arn)["ReplicationTableStatistics"] == []

    dms.add_tags_to_resource(ResourceArn=arn, Tags=[{"Key": "b", "Value": "2"}])
    dms.remove_tags_from_resource(ResourceArn=arn, TagKeys=["a"])
    assert dms.list_tags_for_resource(ResourceArn=arn)["TagList"] == [{"Key": "b", "Value": "2"}]

    dms.delete_replication_config(ReplicationConfigArn=config_arn)
    dms.delete_replication_task(ReplicationTaskArn=task_arn)
    for e in endpoints.values():
        dms.delete_endpoint(EndpointArn=e)
    dms.delete_replication_instance(ReplicationInstanceArn=arn)
    dms.delete_replication_subnet_group(ReplicationSubnetGroupIdentifier="net")
    fails("ResourceNotFoundFault", dms.describe_replication_instances,
          Filters=[{"Name": "replication-instance-arn", "Values": [arn]}])
