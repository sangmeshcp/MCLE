# Operations of the compute, container, load-balancing and DNS services that Terraform fixtures don't reach.
# verifies(L1): aws/ec2: AssociateAddress, CreateNetworkAcl, CreateTags, DeleteNetworkAcl, DeleteTags, DescribeVpcEndpoints, DisassociateAddress, ModifySubnetAttribute, ReplaceRoute
# verifies(L1): aws/ecr: GetLifecyclePolicy, GetRepositoryPolicy, TagResource
# verifies(L1): aws/ecs: ListTagsForResource, ListTaskDefinitions, TagResource
# verifies(L1): aws/elbv2: AddTags, RemoveTags
# verifies(L1): aws/lambda: GetFunctionConcurrency, GetFunctionEventInvokeConfig, GetFunctionRecursionConfig, GetRuntimeManagementConfig, ListTags, TagResource
# verifies(L1): aws/route53: ListHostedZones, UpdateHostedZoneComment
import io
import zipfile

import boto3
import pytest
from botocore.exceptions import ClientError


def client(sandbox, name):
    url, sb = sandbox
    return boto3.client(name, endpoint_url=url, region_name="us-east-1",
                        aws_access_key_id=sb["access_key"], aws_secret_access_key="x")


def test_ecr(sandbox):
    ecr = client(sandbox, "ecr")
    repo = ecr.create_repository(repositoryName="repo")["repository"]
    ecr.tag_resource(resourceArn=repo["repositoryArn"], tags=[{"Key": "a", "Value": "1"}])
    assert ecr.list_tags_for_resource(resourceArn=repo["repositoryArn"])["tags"] == [{"Key": "a", "Value": "1"}]
    for call in (ecr.get_lifecycle_policy, ecr.get_repository_policy):
        with pytest.raises(ClientError) as e:
            call(repositoryName="repo")
        assert e.value.response["Error"]["Code"] in ("LifecyclePolicyNotFoundException", "RepositoryPolicyNotFoundException")


def test_ecs(sandbox):
    ecs = client(sandbox, "ecs")
    td = ecs.register_task_definition(family="f", containerDefinitions=[{"name": "c", "image": "nginx"}])["taskDefinition"]
    assert td["taskDefinitionArn"] in ecs.list_task_definitions()["taskDefinitionArns"]
    cluster = ecs.create_cluster(clusterName="c")["cluster"]["clusterArn"]
    ecs.tag_resource(resourceArn=cluster, tags=[{"key": "a", "value": "1"}])
    assert ecs.list_tags_for_resource(resourceArn=cluster)["tags"] == [{"key": "a", "value": "1"}]


def test_elbv2_tags(sandbox):
    elb = client(sandbox, "elbv2")
    ec2 = client(sandbox, "ec2")
    vpc = ec2.create_vpc(CidrBlock="10.0.0.0/16")["Vpc"]["VpcId"]
    tg = elb.create_target_group(Name="tg", Protocol="HTTP", Port=80, VpcId=vpc)["TargetGroups"][0]["TargetGroupArn"]
    elb.add_tags(ResourceArns=[tg], Tags=[{"Key": "a", "Value": "1"}, {"Key": "b", "Value": "2"}])
    elb.remove_tags(ResourceArns=[tg], TagKeys=["b"])
    tags = elb.describe_tags(ResourceArns=[tg])["TagDescriptions"][0]["Tags"]
    assert tags == [{"Key": "a", "Value": "1"}]


def test_lambda(sandbox):
    lam = client(sandbox, "lambda")
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w") as z:
        z.writestr("index.py", "def handler(e, c): return 1\n")
    fn = lam.create_function(FunctionName="f", Runtime="python3.12", Role="arn:aws:iam::000000000000:role/r",
                             Handler="index.handler", Code={"ZipFile": buf.getvalue()})
    lam.tag_resource(Resource=fn["FunctionArn"], Tags={"a": "1"})
    assert lam.list_tags(Resource=fn["FunctionArn"])["Tags"] == {"a": "1"}
    assert "ReservedConcurrentExecutions" not in lam.get_function_concurrency(FunctionName="f")
    assert lam.get_function_recursion_config(FunctionName="f")["RecursiveLoop"] == "Terminate"
    assert lam.get_runtime_management_config(FunctionName="f")["UpdateRuntimeOn"] == "Auto"
    with pytest.raises(ClientError) as e:
        lam.get_function_event_invoke_config(FunctionName="f")
    assert e.value.response["Error"]["Code"] == "ResourceNotFoundException"


def test_route53(sandbox):
    r53 = client(sandbox, "route53")
    zone = r53.create_hosted_zone(Name="example.com", CallerReference="1")["HostedZone"]
    r53.update_hosted_zone_comment(Id=zone["Id"], Comment="c")
    zones = r53.list_hosted_zones()["HostedZones"]
    assert [(z["Name"], z["Config"]["Comment"], z["ResourceRecordSetCount"]) for z in zones] == [("example.com.", "c", 2)]
    r53.change_resource_record_sets(HostedZoneId=zone["Id"], ChangeBatch={"Changes": [
        {"Action": "CREATE", "ResourceRecordSet": {"Name": "a.example.com", "Type": "A", "TTL": 60,
                                                   "ResourceRecords": [{"Value": "192.0.2.1"}]}}]})
    with pytest.raises(ClientError) as e:
        r53.delete_hosted_zone(Id=zone["Id"])
    assert e.value.response["Error"]["Code"] == "HostedZoneNotEmpty"
    sets = r53.list_resource_record_sets(HostedZoneId=zone["Id"], StartRecordName="a.example.com", MaxItems="1")
    assert sets["ResourceRecordSets"][0]["Name"] == "a.example.com." and sets["IsTruncated"] is False


def test_ec2_networking(sandbox):
    ec2 = client(sandbox, "ec2")
    vpc = ec2.create_vpc(CidrBlock="10.0.0.0/16")["Vpc"]["VpcId"]
    subnet = ec2.create_subnet(VpcId=vpc, CidrBlock="10.0.1.0/24")["Subnet"]["SubnetId"]
    ec2.modify_subnet_attribute(SubnetId=subnet, MapPublicIpOnLaunch={"Value": True})
    assert ec2.describe_subnets(SubnetIds=[subnet])["Subnets"][0]["MapPublicIpOnLaunch"] is True
    ec2.create_tags(Resources=[vpc], Tags=[{"Key": "a", "Value": "1"}, {"Key": "b", "Value": "2"}])
    ec2.delete_tags(Resources=[vpc], Tags=[{"Key": "b"}])
    assert ec2.describe_vpcs(VpcIds=[vpc])["Vpcs"][0]["Tags"] == [{"Key": "a", "Value": "1"}]
    acl = ec2.create_network_acl(VpcId=vpc)["NetworkAcl"]["NetworkAclId"]
    ec2.delete_network_acl(NetworkAclId=acl)
    assert ec2.describe_vpc_endpoints()["VpcEndpoints"] == []
    igw = ec2.create_internet_gateway()["InternetGateway"]["InternetGatewayId"]
    ec2.attach_internet_gateway(InternetGatewayId=igw, VpcId=vpc)
    rtb = ec2.create_route_table(VpcId=vpc)["RouteTable"]["RouteTableId"]
    ec2.create_route(RouteTableId=rtb, DestinationCidrBlock="0.0.0.0/0", GatewayId=igw)
    igw2 = ec2.create_internet_gateway()["InternetGateway"]["InternetGatewayId"]
    ec2.replace_route(RouteTableId=rtb, DestinationCidrBlock="0.0.0.0/0", GatewayId=igw2)
    routes = ec2.describe_route_tables(RouteTableIds=[rtb])["RouteTables"][0]["Routes"]
    assert [r["GatewayId"] for r in routes if r.get("DestinationCidrBlock") == "0.0.0.0/0"] == [igw2]
    inst = ec2.run_instances(ImageId="ami-12345678", InstanceType="t3.micro", MinCount=1, MaxCount=1,
                             SubnetId=subnet)["Instances"][0]["InstanceId"]
    alloc = ec2.allocate_address(Domain="vpc")["AllocationId"]
    assoc = ec2.associate_address(AllocationId=alloc, InstanceId=inst)["AssociationId"]
    assert ec2.describe_addresses(AllocationIds=[alloc])["Addresses"][0]["InstanceId"] == inst
    ec2.disassociate_address(AssociationId=assoc)
    assert "InstanceId" not in ec2.describe_addresses(AllocationIds=[alloc])["Addresses"][0]
