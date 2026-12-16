# verifies(L2): aws/ec2: CreateVpc, DescribeVpcs, DeleteVpc, ModifyVpcAttribute, DescribeVpcAttribute
# verifies(L2): aws/ec2: CreateSubnet, DescribeSubnets, DeleteSubnet, ModifySubnetAttribute, DescribeAvailabilityZones
# verifies(L2): aws/ec2: CreateTags, DeleteTags, DescribeTags
# verifies(L2): aws/ec2: CreateInternetGateway, DescribeInternetGateways, DeleteInternetGateway, AttachInternetGateway, DetachInternetGateway
# verifies(L2): aws/ec2: CreateRouteTable, DescribeRouteTables, DeleteRouteTable, CreateRoute, ReplaceRoute, DeleteRoute, AssociateRouteTable, DisassociateRouteTable
# verifies(L2): aws/ec2: CreateNetworkAcl, DescribeNetworkAcls, DeleteNetworkAcl
# verifies(L2): aws/ec2: CreateSecurityGroup, DescribeSecurityGroups, DeleteSecurityGroup, DescribeSecurityGroupRules
# verifies(L2): aws/ec2: AuthorizeSecurityGroupIngress, AuthorizeSecurityGroupEgress, RevokeSecurityGroupIngress, RevokeSecurityGroupEgress
import boto3
import pytest
from botocore.exceptions import ClientError


@pytest.fixture
def ec2(sandbox):
    url, sb = sandbox
    return boto3.client("ec2", endpoint_url=url, region_name="us-east-1",
                        aws_access_key_id=sb["access_key"], aws_secret_access_key="x")


def code(call, **kw):
    with pytest.raises(ClientError) as e:
        call(**kw)
    return e.value.response["Error"]["Code"]


def make_vpc(ec2):
    return ec2.create_vpc(CidrBlock="10.0.0.0/16")["Vpc"]["VpcId"]


def test_vpc_and_attributes(ec2):
    vpc = ec2.create_vpc(CidrBlock="10.1.0.0/16", TagSpecifications=[
        {"ResourceType": "vpc", "Tags": [{"Key": "Name", "Value": "main"}]}])["Vpc"]
    vpc_id = vpc["VpcId"]
    assert vpc["CidrBlock"] == "10.1.0.0/16" and vpc["State"] in ("pending", "available")
    got = ec2.describe_vpcs(VpcIds=[vpc_id])["Vpcs"][0]
    assert got["VpcId"] == vpc_id and got["Tags"] == [{"Key": "Name", "Value": "main"}]
    assert vpc_id in [v["VpcId"] for v in ec2.describe_vpcs(Filters=[{"Name": "tag:Name", "Values": ["main"]}])["Vpcs"]]
    assert code(ec2.describe_vpcs, VpcIds=["vpc-00000000"]) == "InvalidVpcID.NotFound"

    assert ec2.describe_vpc_attribute(VpcId=vpc_id, Attribute="enableDnsSupport")["EnableDnsSupport"]["Value"] is True
    ec2.modify_vpc_attribute(VpcId=vpc_id, EnableDnsHostnames={"Value": True})
    assert ec2.describe_vpc_attribute(VpcId=vpc_id, Attribute="enableDnsHostnames")["EnableDnsHostnames"]["Value"] is True

    ec2.delete_vpc(VpcId=vpc_id)
    assert code(ec2.describe_vpcs, VpcIds=[vpc_id]) == "InvalidVpcID.NotFound"


def test_subnets_and_zones(ec2):
    vpc = make_vpc(ec2)
    zones = ec2.describe_availability_zones()["AvailabilityZones"]
    assert zones and all(z["State"] == "available" for z in zones)
    sub = ec2.create_subnet(VpcId=vpc, CidrBlock="10.0.1.0/24", AvailabilityZone=zones[0]["ZoneName"])["Subnet"]
    assert sub["VpcId"] == vpc and sub["AvailableIpAddressCount"] > 0
    assert [s["SubnetId"] for s in ec2.describe_subnets(Filters=[{"Name": "vpc-id", "Values": [vpc]}])["Subnets"]] == [sub["SubnetId"]]
    ec2.modify_subnet_attribute(SubnetId=sub["SubnetId"], MapPublicIpOnLaunch={"Value": True})
    assert ec2.describe_subnets(SubnetIds=[sub["SubnetId"]])["Subnets"][0]["MapPublicIpOnLaunch"] is True
    ec2.delete_subnet(SubnetId=sub["SubnetId"])
    assert code(ec2.describe_subnets, SubnetIds=[sub["SubnetId"]]) == "InvalidSubnetID.NotFound"


def test_tags(ec2):
    vpc = make_vpc(ec2)
    ec2.create_tags(Resources=[vpc], Tags=[{"Key": "a", "Value": "1"}, {"Key": "b", "Value": "2"}])
    tags = {t["Key"]: t["Value"] for t in ec2.describe_tags(Filters=[{"Name": "resource-id", "Values": [vpc]}])["Tags"]}
    assert tags == {"a": "1", "b": "2"}
    ec2.delete_tags(Resources=[vpc], Tags=[{"Key": "a"}])
    tags = {t["Key"] for t in ec2.describe_tags(Filters=[{"Name": "resource-id", "Values": [vpc]}])["Tags"]}
    assert tags == {"b"}


def test_internet_gateway_and_routes(ec2):
    vpc = make_vpc(ec2)
    igw = ec2.create_internet_gateway()["InternetGateway"]["InternetGatewayId"]
    ec2.attach_internet_gateway(InternetGatewayId=igw, VpcId=vpc)
    attached = ec2.describe_internet_gateways(InternetGatewayIds=[igw])["InternetGateways"][0]["Attachments"]
    assert attached == [{"VpcId": vpc, "State": "available"}]

    rt = ec2.create_route_table(VpcId=vpc)["RouteTable"]["RouteTableId"]
    ec2.create_route(RouteTableId=rt, DestinationCidrBlock="0.0.0.0/0", GatewayId=igw)
    routes = ec2.describe_route_tables(RouteTableIds=[rt])["RouteTables"][0]["Routes"]
    assert {r["DestinationCidrBlock"] for r in routes} == {"10.0.0.0/16", "0.0.0.0/0"}
    ec2.replace_route(RouteTableId=rt, DestinationCidrBlock="0.0.0.0/0", GatewayId=igw)
    ec2.delete_route(RouteTableId=rt, DestinationCidrBlock="0.0.0.0/0")
    routes = ec2.describe_route_tables(RouteTableIds=[rt])["RouteTables"][0]["Routes"]
    assert {r["DestinationCidrBlock"] for r in routes} == {"10.0.0.0/16"}

    sub = ec2.create_subnet(VpcId=vpc, CidrBlock="10.0.2.0/24")["Subnet"]["SubnetId"]
    assoc = ec2.associate_route_table(RouteTableId=rt, SubnetId=sub)["AssociationId"]
    assert assoc in [a["RouteTableAssociationId"] for a in ec2.describe_route_tables(RouteTableIds=[rt])["RouteTables"][0]["Associations"]]
    ec2.disassociate_route_table(AssociationId=assoc)
    assert ec2.describe_route_tables(RouteTableIds=[rt])["RouteTables"][0]["Associations"] == []

    ec2.delete_route_table(RouteTableId=rt)
    assert code(ec2.describe_route_tables, RouteTableIds=[rt]) == "InvalidRouteTableID.NotFound"
    ec2.detach_internet_gateway(InternetGatewayId=igw, VpcId=vpc)
    assert ec2.describe_internet_gateways(InternetGatewayIds=[igw])["InternetGateways"][0]["Attachments"] == []
    ec2.delete_internet_gateway(InternetGatewayId=igw)
    assert code(ec2.describe_internet_gateways, InternetGatewayIds=[igw]) == "InvalidInternetGatewayID.NotFound"


def test_network_acls(ec2):
    vpc = make_vpc(ec2)
    acl = ec2.create_network_acl(VpcId=vpc)["NetworkAcl"]["NetworkAclId"]
    assert acl in [a["NetworkAclId"] for a in ec2.describe_network_acls(Filters=[{"Name": "vpc-id", "Values": [vpc]}])["NetworkAcls"]]
    ec2.delete_network_acl(NetworkAclId=acl)
    assert code(ec2.describe_network_acls, NetworkAclIds=[acl]) == "InvalidNetworkAclID.NotFound"


def test_security_groups(ec2):
    vpc = make_vpc(ec2)
    sg = ec2.create_security_group(GroupName="web", Description="d", VpcId=vpc)["GroupId"]
    assert code(ec2.create_security_group, GroupName="web", Description="d", VpcId=vpc) == "InvalidGroup.Duplicate"
    got = ec2.describe_security_groups(GroupIds=[sg])["SecurityGroups"][0]
    assert got["GroupName"] == "web" and got["VpcId"] == vpc

    ec2.authorize_security_group_ingress(GroupId=sg, IpPermissions=[
        {"IpProtocol": "tcp", "FromPort": 443, "ToPort": 443, "IpRanges": [{"CidrIp": "0.0.0.0/0"}]}])
    ec2.authorize_security_group_egress(GroupId=sg, IpPermissions=[
        {"IpProtocol": "tcp", "FromPort": 8080, "ToPort": 8080, "IpRanges": [{"CidrIp": "10.0.0.0/8"}]}])
    got = ec2.describe_security_groups(GroupIds=[sg])["SecurityGroups"][0]
    assert [p["FromPort"] for p in got["IpPermissions"]] == [443]
    assert 8080 in [p.get("FromPort") for p in got["IpPermissionsEgress"]]
    rules = ec2.describe_security_group_rules(Filters=[{"Name": "group-id", "Values": [sg]}])["SecurityGroupRules"]
    assert {r["IsEgress"] for r in rules} == {True, False}

    ec2.revoke_security_group_ingress(GroupId=sg, IpPermissions=[
        {"IpProtocol": "tcp", "FromPort": 443, "ToPort": 443, "IpRanges": [{"CidrIp": "0.0.0.0/0"}]}])
    ec2.revoke_security_group_egress(GroupId=sg, IpPermissions=[
        {"IpProtocol": "tcp", "FromPort": 8080, "ToPort": 8080, "IpRanges": [{"CidrIp": "10.0.0.0/8"}]}])
    got = ec2.describe_security_groups(GroupIds=[sg])["SecurityGroups"][0]
    assert got["IpPermissions"] == [] and 8080 not in [p.get("FromPort") for p in got["IpPermissionsEgress"]]

    ec2.delete_security_group(GroupId=sg)
    assert code(ec2.describe_security_groups, GroupIds=[sg]) == "InvalidGroup.NotFound"


def test_zone_state_filter(ec2):
    zones = ec2.describe_availability_zones(Filters=[{"Name": "state", "Values": ["available"]}])["AvailabilityZones"]
    assert zones
    assert ec2.describe_availability_zones(Filters=[{"Name": "state", "Values": ["impaired"]}])["AvailabilityZones"] == []


def test_new_route_table_has_local_route(ec2):
    vpc = make_vpc(ec2)
    rt = ec2.create_route_table(VpcId=vpc)["RouteTable"]
    assert [r["GatewayId"] for r in rt["Routes"]] == ["local"]
    other = ec2.create_route_table(VpcId=vpc)["RouteTable"]
    assert [r["GatewayId"] for r in ec2.describe_route_tables(RouteTableIds=[rt["RouteTableId"]])["RouteTables"][0]["Routes"]] == ["local"]
