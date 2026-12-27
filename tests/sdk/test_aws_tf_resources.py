# Operations behind newer Terraform resources that the fixtures don't call.
# verifies(L1): aws/dax: UpdateSubnetGroup, UpdateParameterGroup, DescribeParameters, DescribeDefaultParameters, DescribeEvents
# verifies(L1): aws/dax: UpdateCluster, IncreaseReplicationFactor, DecreaseReplicationFactor, RebootNode, ListTags, TagResource, UntagResource
# verifies(L1): aws/ec2: ModifyTransitGateway, ModifyTransitGatewayVpcAttachment, GetTransitGatewayRouteTableAssociations, GetTransitGatewayRouteTablePropagations
# verifies(L1): aws/ecr: SetRepositoryPolicy, DeleteRepositoryPolicy
# verifies(L1): aws/elasticache: ModifyUser, ModifyUserGroup
# verifies(L1): aws/lambda: UpdateFunctionEventInvokeConfig, ListFunctionEventInvokeConfigs
# verifies(L1): aws/logs: DescribeDeliverySources, DescribeDeliveryDestinations, DescribeDeliveries, UpdateDeliveryConfiguration
# verifies(L1): aws/logs: PutDeliveryDestinationPolicy, GetDeliveryDestinationPolicy, DeleteDeliveryDestinationPolicy
# verifies(L1): aws/cloudfront: UpdateKeyValueStore, ListKeyValueStores
# verifies(L1): aws/s3: ListBucketMetricsConfigurations
import io
import json
from concurrent.futures import ThreadPoolExecutor
import zipfile

import boto3
import pytest
from botocore.exceptions import ClientError

ROLE = "arn:aws:iam::000000000000:role/fn"


def client(sandbox, name):
    url, sb = sandbox
    return boto3.client(name, endpoint_url=url, region_name="us-east-1",
                        aws_access_key_id=sb["access_key"], aws_secret_access_key="x")


def test_dax(sandbox):
    dax = client(sandbox, "dax")
    dax.create_subnet_group(SubnetGroupName="sn", SubnetIds=["subnet-1"])
    g = dax.update_subnet_group(SubnetGroupName="sn", Description="d", SubnetIds=["subnet-2"])["SubnetGroup"]
    assert g["Description"] == "d" and [s["SubnetIdentifier"] for s in g["Subnets"]] == ["subnet-2"]

    dax.create_parameter_group(ParameterGroupName="pg")
    dax.update_parameter_group(ParameterGroupName="pg", ParameterNameValues=[
        {"ParameterName": "query-ttl-millis", "ParameterValue": "1000"}])
    params = {p["ParameterName"]: p["ParameterValue"]
              for p in dax.describe_parameters(ParameterGroupName="pg")["Parameters"]}
    assert params == {"query-ttl-millis": "1000", "record-ttl-millis": "300000"}
    assert len(dax.describe_default_parameters()["Parameters"]) == 2
    assert {e["SourceName"] for e in dax.describe_events()["Events"]} == {"sn", "pg"}
    groups = [g["ParameterGroupName"] for g in dax.describe_parameter_groups()["ParameterGroups"]]
    assert groups == ["default.dax1.0", "pg"]
    for call in (lambda: dax.create_parameter_group(ParameterGroupName="default.dax1.0"),
                 lambda: dax.delete_parameter_group(ParameterGroupName="default.dax1.0")):
        with pytest.raises(ClientError):
            call()

    c = dax.create_cluster(ClusterName="c", NodeType="dax.t3.small", ReplicationFactor=1, IamRoleArn=ROLE,
                           SubnetGroupName="sn", Tags=[{"Key": "a", "Value": "1"}])["Cluster"]
    assert c["Status"] == "available" and c["TotalNodes"] == 1
    with pytest.raises(ClientError) as e:
        dax.delete_subnet_group(SubnetGroupName="SN")
    assert e.value.response["Error"]["Code"] == "SubnetGroupInUseFault"
    with pytest.raises(ClientError) as e:
        dax.create_cluster(ClusterName="big", NodeType="dax.t3.small", ReplicationFactor=11, IamRoleArn=ROLE)
    assert e.value.response["Error"]["Code"] == "InvalidParameterValueException"
    d = dax.create_cluster(ClusterName="d", NodeType="dax.t3.small", ReplicationFactor=1, IamRoleArn=ROLE,
                           ParameterGroupName="default.dax1.0")["Cluster"]
    assert d["ParameterGroup"]["ParameterGroupName"] == "default.dax1.0"
    assert len(dax.describe_parameters(ParameterGroupName="default.dax1.0")["Parameters"]) == 2
    dax.delete_cluster(ClusterName="d")
    c = dax.update_cluster(ClusterName="c", Description="x", ParameterGroupName="pg")["Cluster"]
    assert c["Description"] == "x" and c["ParameterGroup"]["ParameterGroupName"] == "pg"
    assert dax.increase_replication_factor(ClusterName="c", NewReplicationFactor=3)["Cluster"]["TotalNodes"] == 3
    c = dax.decrease_replication_factor(ClusterName="c", NewReplicationFactor=2)["Cluster"]
    assert len(c["Nodes"]) == 2
    dax.reboot_node(ClusterName="c", NodeId=c["Nodes"][0]["NodeId"])
    c = dax.update_cluster(ClusterName="c", ParameterGroupName="default.dax1.0")["Cluster"]
    assert c["ParameterGroup"]["ParameterGroupName"] == "default.dax1.0"

    arn = c["ClusterArn"]
    dax.tag_resource(ResourceName=arn, Tags=[{"Key": "b", "Value": "2"}])
    dax.untag_resource(ResourceName=arn, TagKeys=["a"])
    assert dax.list_tags(ResourceName=arn)["Tags"] == [{"Key": "b", "Value": "2"}]
    dax.delete_cluster(ClusterName="c")
    with pytest.raises(ClientError) as e:
        dax.describe_clusters(ClusterNames=["c"])
    assert e.value.response["Error"]["Code"] == "ClusterNotFoundFault"


def test_transit_gateway(sandbox):
    ec2 = client(sandbox, "ec2")
    vpc = ec2.create_vpc(CidrBlock="10.0.0.0/16")["Vpc"]["VpcId"]
    subnet = ec2.create_subnet(VpcId=vpc, CidrBlock="10.0.1.0/24")["Subnet"]["SubnetId"]
    with pytest.raises(ClientError) as e:
        ec2.create_transit_gateway(Description="t", DryRun=True)
    assert e.value.response["Error"]["Code"] == "DryRunOperation"
    assert ec2.describe_transit_gateways()["TransitGateways"] == []
    tgw = ec2.create_transit_gateway(Description="t")["TransitGateway"]
    tid = tgw["TransitGatewayId"]
    rtb = tgw["Options"]["AssociationDefaultRouteTableId"]
    t = ec2.modify_transit_gateway(TransitGatewayId=tid, Description="u",
                                   Options={"DnsSupport": "disable"})["TransitGateway"]
    assert t["Description"] == "u" and t["Options"]["DnsSupport"] == "disable"

    att = ec2.create_transit_gateway_vpc_attachment(TransitGatewayId=tid, VpcId=vpc, SubnetIds=[subnet])
    aid = att["TransitGatewayVpcAttachment"]["TransitGatewayAttachmentId"]
    a = ec2.modify_transit_gateway_vpc_attachment(TransitGatewayAttachmentId=aid,
                                                  Options={"ApplianceModeSupport": "enable"})
    assert a["TransitGatewayVpcAttachment"]["Options"]["ApplianceModeSupport"] == "enable"
    assoc = ec2.get_transit_gateway_route_table_associations(TransitGatewayRouteTableId=rtb)["Associations"]
    assert [x["TransitGatewayAttachmentId"] for x in assoc] == [aid]
    props = ec2.get_transit_gateway_route_table_propagations(TransitGatewayRouteTableId=rtb)
    assert props["TransitGatewayRouteTablePropagations"][0]["State"] == "enabled"

    only = ec2.create_transit_gateway(Options={"DefaultRouteTableAssociation": "disable"})["TransitGateway"]
    prop = only["Options"]["PropagationDefaultRouteTableId"]
    assert ec2.get_transit_gateway_route_table_associations(TransitGatewayRouteTableId=prop)["Associations"] == []
    on = ec2.modify_transit_gateway(TransitGatewayId=only["TransitGatewayId"],
                                    Options={"DefaultRouteTableAssociation": "enable"})["TransitGateway"]
    assert on["Options"]["AssociationDefaultRouteTableId"] == prop

    ec2.delete_transit_gateway_vpc_attachment(TransitGatewayAttachmentId=aid)
    gone = ec2.describe_transit_gateway_vpc_attachments(TransitGatewayAttachmentIds=[aid])
    assert gone["TransitGatewayVpcAttachments"][0]["State"] == "deleted"
    assert ec2.get_transit_gateway_route_table_associations(TransitGatewayRouteTableId=rtb)["Associations"] == []


def test_ecr_elasticache_s3_cloudfront(sandbox):
    ecr = client(sandbox, "ecr")
    ecr.create_repository(repositoryName="repo")
    policy = json.dumps({"Version": "2012-10-17", "Statement": []})
    assert ecr.set_repository_policy(repositoryName="repo", policyText=policy)["policyText"] == policy
    assert ecr.get_repository_policy(repositoryName="repo")["policyText"] == policy
    ecr.delete_repository_policy(repositoryName="repo")
    with pytest.raises(ClientError) as e:
        ecr.get_repository_policy(repositoryName="repo")
    assert e.value.response["Error"]["Code"] == "RepositoryPolicyNotFoundException"

    ec = client(sandbox, "elasticache")
    ec.create_user(UserId="u1", UserName="u1", Engine="redis", AccessString="on ~* +@all", NoPasswordRequired=True)
    ec.create_user(UserId="u2", UserName="u2", Engine="redis", AccessString="on ~* +@all", NoPasswordRequired=True)
    assert ec.modify_user(UserId="u1", AccessString="off")["AccessString"] == "off"
    ec.create_user_group(UserGroupId="g", Engine="redis", UserIds=["u1"])
    g = ec.modify_user_group(UserGroupId="g", UserIdsToAdd=["u2"])
    assert sorted(g["UserIds"]) == ["u1", "u2"]
    assert ec.describe_users(UserId="u2")["Users"][0]["Authentication"]["Type"] == "no-password"
    ec.delete_user(UserId="u2")
    assert ec.describe_user_groups(UserGroupId="g")["UserGroups"][0]["UserIds"] == ["u1"]
    ec.create_user_group(UserGroupId="d", Engine="redis", UserIds=["default"])
    assert ec.describe_users(UserId="default")["Users"][0]["Authentication"]["Type"] == "no-password"
    assert [u["UserId"] for u in ec.describe_users()["Users"]][0] == "default"
    ec.create_replication_group(ReplicationGroupId="rg", ReplicationGroupDescription="r",
                                CacheNodeType="cache.t3.micro", Engine="redis")
    rg = ec.modify_replication_group(ReplicationGroupId="rg", UserGroupIdsToAdd=["G"])["ReplicationGroup"]
    assert rg["UserGroupIds"] == ["g"]
    with pytest.raises(ClientError):
        ec.delete_user_group(UserGroupId="g")
    rg = ec.modify_replication_group(ReplicationGroupId="rg", UserGroupIdsToRemove=["g"])["ReplicationGroup"]
    assert rg["UserGroupIds"] == []
    ec.delete_user_group(UserGroupId="g")

    s3 = client(sandbox, "s3")
    s3.create_bucket(Bucket="m")
    s3.put_bucket_metrics_configuration(Bucket="m", Id="all", MetricsConfiguration={"Id": "all"})
    listed = s3.list_bucket_metrics_configurations(Bucket="m")["MetricsConfigurationList"]
    assert [c["Id"] for c in listed] == ["all"]

    cf = client(sandbox, "cloudfront")
    cf.create_key_value_store(Name="kvs", Comment="a")
    etag = cf.describe_key_value_store(Name="kvs")["ETag"]
    kvs = cf.update_key_value_store(Name="kvs", Comment="b", IfMatch=etag)["KeyValueStore"]
    assert kvs["Comment"] == "b"
    assert [k["Name"] for k in cf.list_key_value_stores()["KeyValueStoreList"]["Items"]] == ["kvs"]


def test_lambda_event_invoke_config(sandbox):
    lam = client(sandbox, "lambda")
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w") as z:
        z.writestr("app.py", "def handler(e, c):\n    return e\n")
    lam.create_function(FunctionName="f", Runtime="python3.12", Role=ROLE, Handler="app.handler",
                        Code={"ZipFile": buf.getvalue()})
    lam.put_function_event_invoke_config(FunctionName="f", MaximumRetryAttempts=1)
    c = lam.update_function_event_invoke_config(FunctionName="f", MaximumEventAgeInSeconds=120)
    assert c["MaximumRetryAttempts"] == 1 and c["MaximumEventAgeInSeconds"] == 120
    fail = {"Destination": "arn:aws:sqs:us-east-1:000000000000:f"}
    ok = {"Destination": "arn:aws:sqs:us-east-1:000000000000:s"}
    lam.update_function_event_invoke_config(FunctionName="f", DestinationConfig={"OnFailure": fail})
    c = lam.update_function_event_invoke_config(FunctionName="f", DestinationConfig={"OnSuccess": ok})
    assert c["DestinationConfig"] == {"OnSuccess": ok, "OnFailure": fail}
    configs = lam.list_function_event_invoke_configs(FunctionName="f")["FunctionEventInvokeConfigs"]
    assert [x["FunctionArn"].rsplit(":", 1)[1] for x in configs] == ["$LATEST"]


def test_log_deliveries(sandbox):
    logs = client(sandbox, "logs")
    logs.create_log_group(logGroupName="dest")
    group_arn = logs.describe_log_groups()["logGroups"][0]["arn"]
    logs.put_delivery_source(name="src", resourceArn="arn:aws:bedrock:us-east-1:000000000000:agent/a",
                             logType="APPLICATION_LOGS")
    dest = logs.put_delivery_destination(name="dst", deliveryDestinationConfiguration={
        "destinationResourceArn": group_arn})["deliveryDestination"]
    assert dest["deliveryDestinationType"] == "CWL"
    policy = json.dumps({"Version": "2012-10-17", "Statement": []})
    logs.put_delivery_destination_policy(deliveryDestinationName="dst", deliveryDestinationPolicy=policy)
    got = logs.get_delivery_destination_policy(deliveryDestinationName="dst")
    assert got["policy"]["deliveryDestinationPolicy"] == policy
    logs.delete_delivery_destination_policy(deliveryDestinationName="dst")
    assert "policy" not in logs.get_delivery_destination_policy(deliveryDestinationName="dst")

    d = logs.create_delivery(deliverySourceName="src", deliveryDestinationArn=dest["arn"])["delivery"]
    logs.update_delivery_configuration(id=d["id"], fieldDelimiter=",")
    assert logs.get_delivery(id=d["id"])["delivery"]["fieldDelimiter"] == ","
    assert [s["name"] for s in logs.describe_delivery_sources()["deliverySources"]] == ["src"]
    assert [s["name"] for s in logs.describe_delivery_destinations()["deliveryDestinations"]] == ["dst"]
    assert [x["id"] for x in logs.describe_deliveries()["deliveries"]] == [d["id"]]
    with pytest.raises(ClientError) as e:
        logs.delete_delivery_destination(name="dst")
    assert e.value.response["Error"]["Code"] == "ConflictException"


def test_concurrent_membership_and_bucket_writes(sandbox):
    ec = client(sandbox, "elasticache")
    user = ec.create_user(UserId="cu", UserName="cu", Engine="redis", AccessString="on ~* +@all",
                          NoPasswordRequired=True)
    groups = [f"cg{i}" for i in range(8)]
    with ThreadPoolExecutor(8) as pool:
        jobs = [pool.submit(ec.create_user_group, UserGroupId=g, Engine="redis", UserIds=["cu"]) for g in groups]
        jobs += [pool.submit(ec.modify_user, UserId="cu", AccessString="on ~* +@all") for _ in range(8)]
        jobs += [pool.submit(ec.add_tags_to_resource, ResourceName=user["ARN"],
                             Tags=[{"Key": f"k{i}", "Value": "v"}]) for i in range(8)]
        for j in jobs:
            j.result()
    assert sorted(ec.describe_users(UserId="cu")["Users"][0]["UserGroupIds"]) == groups

    s3 = client(sandbox, "s3")
    for n in range(5):
        bucket = f"race{n}"
        s3.create_bucket(Bucket=bucket)

        def put_metrics():
            try:
                s3.put_bucket_metrics_configuration(Bucket=bucket, Id="m", MetricsConfiguration={"Id": "m"})
            except ClientError:
                pass
        with ThreadPoolExecutor(4) as pool:
            jobs = [pool.submit(put_metrics) for _ in range(3)] + [pool.submit(s3.delete_bucket, Bucket=bucket)]
            for j in jobs:
                j.result()
        assert bucket not in [b["Name"] for b in s3.list_buckets()["Buckets"]]
