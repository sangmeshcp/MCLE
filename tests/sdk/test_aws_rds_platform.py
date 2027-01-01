# verifies(L2): aws/rds: CreateOptionGroup, CopyOptionGroup, ModifyOptionGroup, DeleteOptionGroup, DescribeOptionGroups, DescribeOptionGroupOptions
# verifies(L2): aws/rds: AddRoleToDBCluster, RemoveRoleFromDBCluster, AddRoleToDBInstance, RemoveRoleFromDBInstance
# verifies(L2): aws/rds: CreateDBClusterEndpoint, ModifyDBClusterEndpoint, DeleteDBClusterEndpoint, DescribeDBClusterEndpoints
# verifies(L2): aws/rds: CreateDBProxy, DeleteDBProxy, DescribeDBProxies, CreateDBProxyEndpoint, DeleteDBProxyEndpoint, DescribeDBProxyEndpoints
# verifies(L2): aws/rds: DescribeDBProxyTargetGroups, DescribeDBProxyTargets, ModifyDBProxyTargetGroup, RegisterDBProxyTargets, DeregisterDBProxyTargets
# verifies(L2): aws/rds: CreateDBShardGroup, ModifyDBShardGroup, DeleteDBShardGroup, RebootDBShardGroup, DescribeDBShardGroups
# verifies(L2): aws/rds: CreateGlobalCluster, ModifyGlobalCluster, DeleteGlobalCluster, DescribeGlobalClusters, FailoverGlobalCluster, RemoveFromGlobalCluster
# verifies(L2): aws/rds: CreateEventSubscription, DeleteEventSubscription, DescribeEventSubscriptions, DescribeEventCategories
# verifies(L2): aws/rds: DescribeCertificates, ModifyCertificates, EnableHttpEndpoint, DisableHttpEndpoint, ModifyCurrentDBClusterCapacity
"""RDS option groups, proxies, global clusters, event subscriptions and the rest."""
import json
import time

from aws_catalogue import client, code

ROLE = "arn:aws:iam::000000000000:role/rds"
SUBNETS = ["subnet-a", "subnet-b"]


def instance(rds, name, engine="mysql", **kw):
    args = {"DBInstanceIdentifier": name, "Engine": engine, "DBInstanceClass": "db.t3.micro",
            "MasterUsername": "app", "MasterUserPassword": "password123", "AllocatedStorage": 20, **kw}
    return rds.create_db_instance(**args)["DBInstance"]


def cluster(rds, name, engine="aurora-postgresql", **kw):
    args = {"DBClusterIdentifier": name, "Engine": engine, "MasterUsername": "app",
            "MasterUserPassword": "password123", **kw}
    return rds.create_db_cluster(**args)["DBCluster"]


def test_option_groups_and_roles(mcle):
    rds = client(mcle, "rds")
    rds.create_option_group(OptionGroupName="og1", EngineName="mysql", MajorEngineVersion="8.0",
                            OptionGroupDescription="d", Tags=[{"Key": "a", "Value": "1"}])
    assert code(rds.create_option_group, OptionGroupName="og1", EngineName="mysql",
                MajorEngineVersion="8.0", OptionGroupDescription="d") == "OptionGroupAlreadyExistsFault"
    names = [o["Name"] for o in rds.describe_option_group_options(EngineName="mysql")["OptionGroupOptions"]]
    assert "MARIADB_AUDIT_PLUGIN" in names
    group = rds.modify_option_group(OptionGroupName="og1", OptionsToInclude=[{
        "OptionName": "MARIADB_AUDIT_PLUGIN",
        "OptionSettings": [{"Name": "SERVER_AUDIT_EVENTS", "Value": "CONNECT"}]}])["OptionGroup"]
    assert group["Options"][0]["OptionSettings"][0]["Value"] == "CONNECT"
    assert code(rds.modify_option_group, OptionGroupName="og1",
                OptionsToInclude=[{"OptionName": "NOPE"}]) == "InvalidParameterValue"
    rds.copy_option_group(SourceOptionGroupIdentifier="og1", TargetOptionGroupIdentifier="og2",
                          TargetOptionGroupDescription="copy")
    assert rds.describe_option_groups(OptionGroupName="og2")["OptionGroupsList"][0]["Options"]
    assert rds.describe_option_groups(OptionGroupName="default:mysql-8-0")["OptionGroupsList"]

    made = instance(rds, "one", OptionGroupName="og1")
    assert made["OptionGroupMemberships"][0]["OptionGroupName"] == "og1"
    assert code(rds.delete_option_group, OptionGroupName="og1") == "InvalidOptionGroupStateFault"
    assert code(instance, rds=rds, name="two", engine="postgres", OptionGroupName="og1") \
        == "InvalidParameterCombination"
    rds.modify_option_group(OptionGroupName="og2", OptionsToRemove=["MARIADB_AUDIT_PLUGIN"])
    rds.delete_option_group(OptionGroupName="og2")
    assert code(rds.describe_option_groups, OptionGroupName="og2") == "OptionGroupNotFoundFault"
    assert rds.list_tags_for_resource(ResourceName="arn:aws:rds:us-east-1:000000000000:og:og1")["TagList"]

    rds.add_role_to_db_instance(DBInstanceIdentifier="one", RoleArn=ROLE, FeatureName="S3_INTEGRATION")
    assert code(rds.add_role_to_db_instance, DBInstanceIdentifier="one", RoleArn=ROLE,
                FeatureName="S3_INTEGRATION") == "DBInstanceRoleAlreadyExists"
    got = rds.describe_db_instances(DBInstanceIdentifier="one")["DBInstances"][0]
    assert got["AssociatedRoles"][0]["RoleArn"] == ROLE
    rds.remove_role_from_db_instance(DBInstanceIdentifier="one", RoleArn=ROLE, FeatureName="S3_INTEGRATION")
    assert code(rds.remove_role_from_db_instance, DBInstanceIdentifier="one", RoleArn=ROLE,
                FeatureName="S3_INTEGRATION") == "DBInstanceRoleNotFound"
    cluster(rds, "roles")
    rds.add_role_to_db_cluster(DBClusterIdentifier="roles", RoleArn=ROLE)
    assert rds.describe_db_clusters(DBClusterIdentifier="roles")["DBClusters"][0]["AssociatedRoles"]
    rds.remove_role_from_db_cluster(DBClusterIdentifier="roles", RoleArn=ROLE)


def test_cluster_endpoints_shard_groups_and_data_api(mcle):
    rds = client(mcle, "rds", region="eu-west-1")
    made = cluster(rds, "ep")
    instance(rds, "ep-1", "aurora-postgresql", DBClusterIdentifier="ep")
    custom = rds.create_db_cluster_endpoint(DBClusterIdentifier="ep", DBClusterEndpointIdentifier="readers",
                                            EndpointType="READER", StaticMembers=["ep-1"])
    assert custom["EndpointType"] == "CUSTOM" and custom["CustomEndpointType"] == "READER"
    assert code(rds.create_db_cluster_endpoint, DBClusterIdentifier="ep", DBClusterEndpointIdentifier="x",
                EndpointType="ANY", ExcludedMembers=["nope"]) == "DBInstanceNotFound"
    assert rds.modify_db_cluster_endpoint(DBClusterEndpointIdentifier="readers",
                                          EndpointType="ANY")["CustomEndpointType"] == "ANY"
    listed = rds.describe_db_cluster_endpoints(DBClusterIdentifier="ep")["DBClusterEndpoints"]
    assert sorted(e["EndpointType"] for e in listed) == ["CUSTOM", "READER", "WRITER"]
    rds.delete_db_cluster_endpoint(DBClusterEndpointIdentifier="readers")
    assert code(rds.delete_db_cluster_endpoint,
                DBClusterEndpointIdentifier="readers") == "DBClusterEndpointNotFoundFault"

    shard = rds.create_db_shard_group(DBShardGroupIdentifier="sg", DBClusterIdentifier="ep", MaxACU=64)
    assert shard["MaxACU"] == 64 and shard["Status"] == "available"
    assert rds.modify_db_shard_group(DBShardGroupIdentifier="sg", MaxACU=128)["MaxACU"] == 128
    rds.reboot_db_shard_group(DBShardGroupIdentifier="sg")
    assert rds.describe_db_shard_groups()["DBShardGroups"][0]["DBShardGroupIdentifier"] == "sg"
    assert code(rds.modify_db_shard_group, DBShardGroupIdentifier="sg", MinACU=999) == "InvalidParameterValue"
    rds.delete_db_shard_group(DBShardGroupIdentifier="sg")

    arn = made["DBClusterArn"]
    assert rds.enable_http_endpoint(ResourceArn=arn)["HttpEndpointEnabled"] is True
    assert rds.disable_http_endpoint(ResourceArn=arn)["HttpEndpointEnabled"] is False
    assert code(rds.enable_http_endpoint, ResourceArn=arn + "x") == "ResourceNotFoundFault"
    assert code(rds.modify_current_db_cluster_capacity, DBClusterIdentifier="ep",
                Capacity=4) == "InvalidDBClusterStateFault"
    cluster(rds, "sless", EngineMode="serverless")
    assert rds.modify_current_db_cluster_capacity(DBClusterIdentifier="sless", Capacity=8)["PendingCapacity"] == 8


def test_proxies(mcle):
    rds = client(mcle, "rds", region="us-east-2")
    proxy = rds.create_db_proxy(DBProxyName="px", EngineFamily="POSTGRESQL", RoleArn=ROLE,
                                VpcSubnetIds=SUBNETS, Auth=[{"AuthScheme": "SECRETS", "IAMAuth": "DISABLED"}])
    proxy = proxy["DBProxy"]
    assert proxy["Status"] == "available" and ":db-proxy:prx-" in proxy["DBProxyArn"]
    cluster(rds, "pxc")
    instance(rds, "pxc-1", "aurora-postgresql", DBClusterIdentifier="pxc")
    instance(rds, "pxm", "mysql")
    assert code(rds.register_db_proxy_targets, DBProxyName="px",
                DBInstanceIdentifiers=["pxm"]) == "InvalidParameterValue"
    added = rds.register_db_proxy_targets(DBProxyName="px", DBClusterIdentifiers=["pxc"])["DBProxyTargets"]
    assert [t["Type"] for t in added] == ["TRACKED_CLUSTER", "RDS_INSTANCE"]
    assert code(rds.register_db_proxy_targets, DBProxyName="px",
                DBClusterIdentifiers=["pxc"]) == "DBProxyTargetAlreadyRegisteredFault"
    assert rds.describe_db_proxy_targets(DBProxyName="px")["Targets"][1]["Role"] == "READ_WRITE"
    group = rds.modify_db_proxy_target_group(
        DBProxyName="px", TargetGroupName="default",
        ConnectionPoolConfig={"MaxConnectionsPercent": 60, "MaxIdleConnectionsPercent": 10})
    assert group["DBProxyTargetGroup"]["ConnectionPoolConfig"]["MaxConnectionsPercent"] == 60
    assert rds.describe_db_proxy_target_groups(DBProxyName="px")["TargetGroups"][0]["IsDefault"]
    rds.deregister_db_proxy_targets(DBProxyName="px", DBClusterIdentifiers=["pxc"])
    assert not rds.describe_db_proxy_targets(DBProxyName="px")["Targets"]

    end = rds.create_db_proxy_endpoint(DBProxyName="px", DBProxyEndpointName="ro", VpcSubnetIds=SUBNETS,
                                       TargetRole="READ_ONLY")["DBProxyEndpoint"]
    assert end["TargetRole"] == "READ_ONLY"
    assert rds.describe_db_proxy_endpoints(DBProxyName="px")["DBProxyEndpoints"][0]["DBProxyEndpointName"] == "ro"
    rds.delete_db_proxy_endpoint(DBProxyEndpointName="ro")
    assert [p["DBProxyName"] for p in rds.describe_db_proxies()["DBProxies"]] == ["px"]
    rds.delete_db_proxy(DBProxyName="px")
    assert code(rds.describe_db_proxies, DBProxyName="px") == "DBProxyNotFoundFault"


def test_global_clusters(mcle):
    east = client(mcle, "rds", region="ap-south-1")
    west = client(mcle, "rds", region="ap-northeast-1")
    primary = cluster(east, "gp")
    made = east.create_global_cluster(GlobalClusterIdentifier="gc",
                                      SourceDBClusterIdentifier=primary["DBClusterArn"])["GlobalCluster"]
    assert made["GlobalClusterMembers"][0]["IsWriter"] is True
    secondary = cluster(west, "gs", GlobalClusterIdentifier="gc")
    got = west.describe_global_clusters(GlobalClusterIdentifier="gc")["GlobalClusters"][0]
    assert got["GlobalClusterMembers"][0]["Readers"] == [secondary["DBClusterArn"]]
    assert code(west.delete_db_cluster, DBClusterIdentifier="gs",
                SkipFinalSnapshot=True) == "InvalidDBClusterStateFault"
    flipped = east.failover_global_cluster(GlobalClusterIdentifier="gc",
                                           TargetDbClusterIdentifier=secondary["DBClusterArn"])["GlobalCluster"]
    assert [m["IsWriter"] for m in flipped["GlobalClusterMembers"]] == [False, True]
    assert code(east.remove_from_global_cluster, GlobalClusterIdentifier="gc",
                DbClusterIdentifier=secondary["DBClusterArn"]) == "InvalidGlobalClusterStateFault"
    assert code(east.delete_global_cluster, GlobalClusterIdentifier="gc") == "InvalidGlobalClusterStateFault"
    east.modify_global_cluster(GlobalClusterIdentifier="gc", NewGlobalClusterIdentifier="gc2",
                               DeletionProtection=True)
    assert code(east.delete_global_cluster, GlobalClusterIdentifier="gc2") == "InvalidParameterCombination"
    east.modify_global_cluster(GlobalClusterIdentifier="gc2", DeletionProtection=False)
    east.remove_from_global_cluster(GlobalClusterIdentifier="gc2", DbClusterIdentifier=primary["DBClusterArn"])
    east.remove_from_global_cluster(GlobalClusterIdentifier="gc2", DbClusterIdentifier=secondary["DBClusterArn"])
    east.delete_global_cluster(GlobalClusterIdentifier="gc2")
    assert code(east.describe_global_clusters, GlobalClusterIdentifier="gc2") == "GlobalClusterNotFoundFault"
    west.delete_db_cluster(DBClusterIdentifier="gs", SkipFinalSnapshot=True)


def test_event_subscriptions_and_certificates(mcle):
    region = "ca-central-1"
    rds = client(mcle, "rds", region=region)
    sns = client(mcle, "sns", region=region)
    sqs = client(mcle, "sqs", region=region)
    topic = sns.create_topic(Name="rds-events")["TopicArn"]
    queue = sqs.create_queue(QueueName="rds-events")["QueueUrl"]
    arn = sqs.get_queue_attributes(QueueUrl=queue, AttributeNames=["QueueArn"])["Attributes"]["QueueArn"]
    sns.subscribe(TopicArn=topic, Protocol="sqs", Endpoint=arn)

    made = rds.create_event_subscription(SubscriptionName="sub", SnsTopicArn=topic, SourceType="db-instance",
                                         EventCategories=["creation"])["EventSubscription"]
    assert made["Status"] == "active" and made["EventCategoriesList"] == ["creation"]
    assert code(rds.create_event_subscription, SubscriptionName="bad", SnsTopicArn=topic,
                SourceType="db-instance", EventCategories=["nope"]) == "SubscriptionCategoryNotFound"
    assert rds.describe_event_subscriptions()["EventSubscriptionsList"][0]["CustSubscriptionId"] == "sub"
    assert rds.describe_event_categories(SourceType="db-cluster")["EventCategoriesMapList"][0]["EventCategories"]

    certs = rds.describe_certificates()
    assert certs["DefaultCertificateForNewLaunches"] == "rds-ca-rsa2048-g1"
    chosen = rds.modify_certificates(CertificateIdentifier="rds-ca-ecc384-g1")["Certificate"]
    assert chosen["CustomerOverride"] is True
    assert instance(rds, "evented")["CACertificateIdentifier"] == "rds-ca-ecc384-g1"
    rds.modify_certificates(RemoveCustomerOverride=True)
    assert code(rds.describe_certificates, CertificateIdentifier="nope") == "CertificateNotFound"

    messages = []
    for _ in range(50):
        messages = sqs.receive_message(QueueUrl=queue, MaxNumberOfMessages=10).get("Messages", [])
        if messages:
            break
        time.sleep(0.1)
    body = json.loads(json.loads(messages[0]["Body"])["Message"])
    assert body["Source ID"] == "evented" and body["Event Message"] == "DB instance created"
    rds.delete_event_subscription(SubscriptionName="sub")
    assert code(rds.delete_event_subscription, SubscriptionName="sub") == "SubscriptionNotFound"
