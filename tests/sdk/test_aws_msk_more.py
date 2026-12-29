# verifies(L2): aws/kafka: CreateConfiguration, DescribeConfiguration, DescribeConfigurationRevision, ListConfigurations
# verifies(L2): aws/kafka: ListConfigurationRevisions, UpdateConfiguration, DeleteConfiguration, ListKafkaVersions, ListNodes
# verifies(L2): aws/kafka: UpdateBrokerCount, UpdateBrokerType, UpdateBrokerStorage, UpdateClusterKafkaVersion
# verifies(L2): aws/kafka: DescribeClusterOperation, DescribeClusterOperationV2, ListClusterOperations, ListClusterOperationsV2
import uuid

from test_aws_cognito import client, error, url  # noqa: F401
from test_aws_iam_resources import user


def test_configurations_and_updates(mcle):
    msk = client(mcle, "kafka")
    name = f"c{uuid.uuid4().hex[:8]}"
    made = msk.create_configuration(Name=name, ServerProperties=b"auto.create.topics.enable=true")
    arn = made["Arn"]
    assert made["LatestRevision"]["Revision"] == 1
    assert error(msk.create_configuration, Name=name, ServerProperties=b"a=1") == "ConflictException"
    msk.update_configuration(Arn=arn, ServerProperties=b"num.partitions=3")
    assert msk.describe_configuration(Arn=arn)["LatestRevision"]["Revision"] == 2
    revision = msk.describe_configuration_revision(Arn=arn, Revision=2)
    assert revision["ServerProperties"] == b"num.partitions=3"
    assert len(msk.list_configuration_revisions(Arn=arn)["Revisions"]) == 2
    assert arn in [c["Arn"] for c in msk.list_configurations()["Configurations"]]
    msk.delete_configuration(Arn=arn)
    assert error(msk.describe_configuration, Arn=arn) == "BadRequestException"
    assert any(v["Version"] == "3.6.0" for v in msk.list_kafka_versions()["KafkaVersions"])

    cluster = msk.create_cluster(
        ClusterName=name, KafkaVersion="3.6.0", NumberOfBrokerNodes=2,
        BrokerNodeGroupInfo={"InstanceType": "kafka.t3.small", "ClientSubnets": ["subnet-a", "subnet-b"]})
    cluster = cluster["ClusterArn"]
    assert len(msk.list_nodes(ClusterArn=cluster)["NodeInfoList"]) == 2

    def version():
        return msk.describe_cluster(ClusterArn=cluster)["ClusterInfo"]["CurrentVersion"]

    old = version()
    grown = msk.update_broker_count(ClusterArn=cluster, CurrentVersion=old, TargetNumberOfBrokerNodes=4)
    assert error(msk.update_broker_count, ClusterArn=cluster, CurrentVersion=old,
                 TargetNumberOfBrokerNodes=6) == "BadRequestException"
    msk.update_broker_type(ClusterArn=cluster, CurrentVersion=version(), TargetInstanceType="kafka.m5.large")
    msk.update_broker_storage(ClusterArn=cluster, CurrentVersion=version(),
                              TargetBrokerEBSVolumeInfo=[{"KafkaBrokerNodeId": "All", "VolumeSizeGB": 200}])
    msk.update_cluster_kafka_version(ClusterArn=cluster, CurrentVersion=version(), TargetKafkaVersion="3.8.x")
    info = msk.describe_cluster(ClusterArn=cluster)["ClusterInfo"]
    assert info["NumberOfBrokerNodes"] == 4
    assert info["BrokerNodeGroupInfo"]["InstanceType"] == "kafka.m5.large"
    assert info["CurrentBrokerSoftwareInfo"]["KafkaVersion"] == "3.8.x"
    operation = msk.describe_cluster_operation(ClusterOperationArn=grown["ClusterOperationArn"])
    assert operation["ClusterOperationInfo"]["OperationState"] == "UPDATE_COMPLETE"
    v2 = msk.describe_cluster_operation_v2(ClusterOperationArn=grown["ClusterOperationArn"])
    assert v2["ClusterOperationInfo"]["OperationType"] == "INCREASE_BROKER_COUNT"
    assert len(msk.list_cluster_operations(ClusterArn=cluster)["ClusterOperationInfoList"]) == 4
    assert len(msk.list_cluster_operations_v2(ClusterArn=cluster)["ClusterOperationInfoList"]) == 4
    msk.delete_cluster(ClusterArn=cluster)


def test_new_operations_are_authorized(url):
    nobody = client(url, "kafka", **user(url, ["s3:ListAllMyBuckets"], ["*"]))
    assert error(nobody.list_configurations) == "AccessDeniedException"
    allowed = client(url, "kafka", **user(url, ["kafka:ListConfigurations"], ["*"]))
    assert allowed.list_configurations()["Configurations"] == []
