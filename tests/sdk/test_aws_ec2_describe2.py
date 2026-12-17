# verifies(L2): aws/ec2: DescribeVolumes, DescribeNetworkInterfaces
# verifies(L2): aws/ec2: GetTransitGatewayRouteTableAssociations, GetTransitGatewayRouteTablePropagations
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


def network(ec2, cidr="10.2.0.0/16", sub="10.2.1.0/24"):
    vpc = ec2.create_vpc(CidrBlock=cidr)["Vpc"]["VpcId"]
    return vpc, ec2.create_subnet(VpcId=vpc, CidrBlock=sub)["Subnet"]["SubnetId"]


def test_volumes_follow_instances(ec2):
    vpc, subnet = network(ec2)
    first, second = [ec2.run_instances(ImageId="ami-12345678", MinCount=1, MaxCount=1, SubnetId=subnet)["Instances"][0]
                     for _ in range(2)]
    vols = {i["InstanceId"]: i["BlockDeviceMappings"][0]["Ebs"]["VolumeId"] for i in (first, second)}

    listed = ec2.describe_volumes()["Volumes"]
    assert sorted(v["VolumeId"] for v in listed) == sorted(vols.values())
    v = ec2.describe_volumes(VolumeIds=[vols[first["InstanceId"]]])["Volumes"][0]
    assert v["Size"] == 8 and v["State"] == "in-use"
    assert v["Attachments"][0]["InstanceId"] == first["InstanceId"]

    by_instance = ec2.describe_volumes(Filters=[{"Name": "attachment.instance-id", "Values": [second["InstanceId"]]}])["Volumes"]
    assert [x["VolumeId"] for x in by_instance] == [vols[second["InstanceId"]]]
    assert ec2.describe_volumes(Filters=[{"Name": "volume-type", "Values": ["io2"]}])["Volumes"] == []

    assert code(ec2.describe_volumes, VolumeIds=["vol-0123456789abcdef0"]) == "InvalidVolume.NotFound"

    ec2.terminate_instances(InstanceIds=[first["InstanceId"]])
    assert [x["VolumeId"] for x in ec2.describe_volumes()["Volumes"]] == [vols[second["InstanceId"]]]


def test_network_interfaces_follow_instances(ec2):
    vpc, subnet = network(ec2, "10.3.0.0/16", "10.3.1.0/24")
    inst = ec2.run_instances(ImageId="ami-12345678", MinCount=1, MaxCount=1, SubnetId=subnet)["Instances"][0]
    eni_id = inst["NetworkInterfaces"][0]["NetworkInterfaceId"]

    enis = ec2.describe_network_interfaces()["NetworkInterfaces"]
    assert [e["NetworkInterfaceId"] for e in enis] == [eni_id]
    eni = enis[0]
    assert eni["SubnetId"] == subnet and eni["VpcId"] == vpc and eni["Status"] == "in-use"
    assert eni["PrivateIpAddress"] == inst["PrivateIpAddress"]
    assert eni["Attachment"]["InstanceId"] == inst["InstanceId"]
    assert eni["Attachment"]["AttachmentId"] == inst["NetworkInterfaces"][0]["Attachment"]["AttachmentId"]

    assert ec2.describe_network_interfaces(NetworkInterfaceIds=[eni_id])["NetworkInterfaces"][0]["NetworkInterfaceId"] == eni_id
    assert len(ec2.describe_network_interfaces(Filters=[{"Name": "subnet-id", "Values": [subnet]}])["NetworkInterfaces"]) == 1
    assert ec2.describe_network_interfaces(Filters=[{"Name": "subnet-id", "Values": ["subnet-0"]}])["NetworkInterfaces"] == []
    assert code(ec2.describe_network_interfaces, NetworkInterfaceIds=["eni-0123456789abcdef0"]) == "InvalidNetworkInterfaceID.NotFound"

    ec2.terminate_instances(InstanceIds=[inst["InstanceId"]])
    assert ec2.describe_network_interfaces()["NetworkInterfaces"] == []


def test_transit_gateway_route_table_associations(ec2):
    tgw = ec2.create_transit_gateway(Description="hub")["TransitGateway"]
    assoc_rtb = tgw["Options"]["AssociationDefaultRouteTableId"]
    prop_rtb = tgw["Options"]["PropagationDefaultRouteTableId"]
    vpc, subnet = network(ec2, "10.4.0.0/16", "10.4.1.0/24")
    att = ec2.create_transit_gateway_vpc_attachment(TransitGatewayId=tgw["TransitGatewayId"], VpcId=vpc,
                                                    SubnetIds=[subnet])["TransitGatewayVpcAttachment"]

    assoc = ec2.get_transit_gateway_route_table_associations(TransitGatewayRouteTableId=assoc_rtb)["Associations"]
    assert [(a["TransitGatewayAttachmentId"], a["ResourceId"], a["ResourceType"], a["State"]) for a in assoc] == [
        (att["TransitGatewayAttachmentId"], vpc, "vpc", "associated")]
    prop = ec2.get_transit_gateway_route_table_propagations(TransitGatewayRouteTableId=prop_rtb)["TransitGatewayRouteTablePropagations"]
    assert [(p["TransitGatewayAttachmentId"], p["State"]) for p in prop] == [(att["TransitGatewayAttachmentId"], "enabled")]

    assert ec2.get_transit_gateway_route_table_associations(
        TransitGatewayRouteTableId=assoc_rtb,
        Filters=[{"Name": "resource-id", "Values": ["vpc-0"]}])["Associations"] == []
    assert code(ec2.get_transit_gateway_route_table_associations, TransitGatewayRouteTableId="tgw-rtb-0123456789abcdef0") == "InvalidRouteTableID.NotFound"
    assert code(ec2.get_transit_gateway_route_table_propagations, TransitGatewayRouteTableId="tgw-rtb-0123456789abcdef0") == "InvalidRouteTableID.NotFound"

    ec2.delete_transit_gateway_vpc_attachment(TransitGatewayAttachmentId=att["TransitGatewayAttachmentId"])
    assert ec2.get_transit_gateway_route_table_associations(TransitGatewayRouteTableId=assoc_rtb)["Associations"] == []
