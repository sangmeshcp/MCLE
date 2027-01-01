# verifies(L2): aws/ec2: CreateVpnGateway, DescribeVpnGateways, AttachVpnGateway, DetachVpnGateway, DeleteVpnGateway, CreateCustomerGateway, DescribeCustomerGateways, DeleteCustomerGateway, CreateVpnConnection, DescribeVpnConnections, DeleteVpnConnection
# verifies(L2): aws/ec2: CreateTransitGatewayRouteTable, DescribeTransitGatewayRouteTables, DeleteTransitGatewayRouteTable, AssociateTransitGatewayRouteTable, DisassociateTransitGatewayRouteTable, EnableTransitGatewayRouteTablePropagation, DisableTransitGatewayRouteTablePropagation, CreateTransitGatewayRoute, DeleteTransitGatewayRoute, SearchTransitGatewayRoutes, DescribeTransitGatewayAttachments
# verifies(L2): aws/ec2: CreateTransitGatewayPeeringAttachment, DescribeTransitGatewayPeeringAttachments, AcceptTransitGatewayPeeringAttachment, RejectTransitGatewayPeeringAttachment, DeleteTransitGatewayPeeringAttachment
# verifies(L2): aws/ec2: AssociateVpcCidrBlock, DisassociateVpcCidrBlock, AssociateSubnetCidrBlock, DisassociateSubnetCidrBlock, CreateSubnetCidrReservation, GetSubnetCidrReservations, DeleteSubnetCidrReservation, AssignPrivateIpAddresses, UnassignPrivateIpAddresses, AssignIpv6Addresses, UnassignIpv6Addresses, ModifyVpcTenancy, CreateDefaultVpc, CreateDefaultSubnet
# verifies(L2): aws/ec2: RequestSpotInstances, DescribeSpotInstanceRequests, CancelSpotInstanceRequests, DescribeSpotPriceHistory, CreateSpotDatafeedSubscription, DescribeSpotDatafeedSubscription, DeleteSpotDatafeedSubscription, RequestSpotFleet, DescribeSpotFleetRequests, DescribeSpotFleetInstances, ModifySpotFleetRequest, CancelSpotFleetRequests, CreateFleet, DescribeFleets, DescribeFleetInstances, DeleteFleets
# verifies(L2): aws/ec2: CreateVpcEndpointServiceConfiguration, DescribeVpcEndpointServiceConfigurations, ModifyVpcEndpointServiceConfiguration, DeleteVpcEndpointServiceConfigurations, DescribeVpcEndpointServicePermissions, ModifyVpcEndpointServicePermissions, DescribeVpcEndpointServices
# verifies(L2): aws/ec2: GetEbsEncryptionByDefault, EnableEbsEncryptionByDefault, DisableEbsEncryptionByDefault, ModifyEbsDefaultKmsKeyId, DescribeSnapshotAttribute, ModifySnapshotAttribute, ResetSnapshotAttribute, CopySnapshot, CreateSnapshots, ModifyVolumeAttribute, EnableVolumeIO
# verifies(L2): aws/ec2: AssociateIamInstanceProfile, DescribeIamInstanceProfileAssociations, ReplaceIamInstanceProfileAssociation, DisassociateIamInstanceProfile, AllocateHosts, DescribeHosts, ModifyHosts, ReleaseHosts, CreateCarrierGateway, DescribeCarrierGateways, DeleteCarrierGateway, DescribeReservedInstances, DescribeReservedInstancesOfferings, PurchaseReservedInstancesOffering
# verifies(L2): aws/ec2: GetConsoleOutput, GetPasswordData, GetInstanceUefiData, GetLaunchTemplateData, ModifyInstanceMetadataOptions, MonitorInstances, UnmonitorInstances, ModifySecurityGroupRules, UpdateSecurityGroupRuleDescriptionsIngress, UpdateSecurityGroupRuleDescriptionsEgress, ReplaceRouteTableAssociation, ResetImageAttribute, ResetNetworkInterfaceAttribute, GetSecurityGroupsForVpc, GetManagedResourceVisibility
# verifies(L2): aws/ec2: DescribeVpcClassicLink, DescribeVpcClassicLinkDnsSupport, EnableVpcClassicLink, DisableVpcClassicLink, EnableVpcClassicLinkDnsSupport, DisableVpcClassicLinkDnsSupport
import pytest
from botocore.exceptions import ClientError

from test_aws_cloudformation import client, code


def failing(call, expected, **kwargs):
    with pytest.raises(ClientError) as e:
        call(**kwargs)
    assert code(e) == expected, (code(e), str(e.value))


def ec2_client(sandbox, region="us-east-1"):
    url, sb = sandbox
    return client(url, "ec2", sb["access_key"]) if region == "us-east-1" else __import__("boto3").client(
        "ec2", endpoint_url=url, region_name=region, aws_access_key_id=sb["access_key"], aws_secret_access_key="x")


def network(ec2, cidr="10.0.0.0/16"):
    vpc = ec2.create_vpc(CidrBlock=cidr)["Vpc"]["VpcId"]
    subnet = ec2.create_subnet(VpcId=vpc, CidrBlock=cidr.replace("0.0/16", "1.0/24"))["Subnet"]["SubnetId"]
    return vpc, subnet


def instance(ec2, **kw):
    return ec2.run_instances(ImageId="ami-1", MinCount=1, MaxCount=1, **kw)["Instances"][0]


def state_of(ec2, instance_id):
    return ec2.describe_instances(InstanceIds=[instance_id])["Reservations"][0]["Instances"][0]["State"]["Name"]


def test_vpn(sandbox):
    ec2 = ec2_client(sandbox)
    vpc, _ = network(ec2)
    vgw = ec2.create_vpn_gateway(Type="ipsec.1", AmazonSideAsn=64620, TagSpecifications=[
        {"ResourceType": "vpn-gateway", "Tags": [{"Key": "Name", "Value": "edge"}]}])["VpnGateway"]
    gid = vgw["VpnGatewayId"]
    assert vgw["AmazonSideAsn"] == 64620 and vgw["State"] == "available"
    assert ec2.attach_vpn_gateway(VpcId=vpc, VpnGatewayId=gid)["VpcAttachment"]["State"] == "attaching"
    found = ec2.describe_vpn_gateways(Filters=[{"Name": "attachment.vpc-id", "Values": [vpc]},
                                               {"Name": "tag:Name", "Values": ["edge"]}])["VpnGateways"]
    assert found[0]["VpcAttachments"] == [{"VpcId": vpc, "State": "attached"}]
    failing(ec2.delete_vpc, "DependencyViolation", VpcId=vpc)
    failing(ec2.delete_vpn_gateway, "IncorrectState", VpnGatewayId=gid)

    cgw = ec2.create_customer_gateway(Type="ipsec.1", BgpAsn=65010, IpAddress="203.0.113.5")["CustomerGateway"]
    cid = cgw["CustomerGatewayId"]
    assert cgw["BgpAsn"] == "65010"
    again = ec2.create_customer_gateway(Type="ipsec.1", BgpAsn=65010, IpAddress="203.0.113.5")
    assert again["CustomerGateway"]["CustomerGatewayId"] == cid
    assert len(ec2.describe_customer_gateways(CustomerGatewayIds=[cid])["CustomerGateways"]) == 1

    failing(ec2.create_vpn_connection, "InvalidParameterValue", CustomerGatewayId=cid, Type="ipsec.1")
    vpn = ec2.create_vpn_connection(CustomerGatewayId=cid, Type="ipsec.1", VpnGatewayId=gid,
                                    Options={"StaticRoutesOnly": True})["VpnConnection"]
    vid = vpn["VpnConnectionId"]
    assert vpn["Options"]["StaticRoutesOnly"] and len(vpn["Options"]["TunnelOptions"]) == 2
    assert [t["Status"] for t in vpn["VgwTelemetry"]] == ["DOWN", "DOWN"]
    assert vpn["Options"]["TunnelOptions"][0]["PreSharedKey"] in vpn["CustomerGatewayConfiguration"]
    assert ec2.describe_vpn_connections(Filters=[{"Name": "customer-gateway-id", "Values": [cid]}])["VpnConnections"]
    failing(ec2.delete_customer_gateway, "IncorrectState", CustomerGatewayId=cid)
    ec2.delete_vpn_connection(VpnConnectionId=vid)
    assert ec2.describe_vpn_connections(VpnConnectionIds=[vid])["VpnConnections"][0]["State"] == "deleted"
    ec2.delete_customer_gateway(CustomerGatewayId=cid)
    ec2.detach_vpn_gateway(VpcId=vpc, VpnGatewayId=gid)
    failing(ec2.detach_vpn_gateway, "InvalidVpnGatewayAttachment.NotFound", VpcId=vpc, VpnGatewayId=gid)
    ec2.delete_vpn_gateway(VpnGatewayId=gid)


def test_transit_gateway_routing(sandbox):
    ec2 = ec2_client(sandbox)
    vpc, subnet = network(ec2)
    gateway = ec2.create_transit_gateway()["TransitGateway"]
    tgw = gateway["TransitGatewayId"]
    default = gateway["Options"]["AssociationDefaultRouteTableId"]
    tables = ec2.describe_transit_gateway_route_tables(
        Filters=[{"Name": "transit-gateway-id", "Values": [tgw]}])["TransitGatewayRouteTables"]
    assert [t["TransitGatewayRouteTableId"] for t in tables] == [default]
    assert tables[0]["DefaultAssociationRouteTable"] and tables[0]["DefaultPropagationRouteTable"]
    att = ec2.create_transit_gateway_vpc_attachment(
        TransitGatewayId=tgw, VpcId=vpc, SubnetIds=[subnet])["TransitGatewayVpcAttachment"]["TransitGatewayAttachmentId"]
    listed = ec2.describe_transit_gateway_attachments(
        Filters=[{"Name": "resource-id", "Values": [vpc]}])["TransitGatewayAttachments"][0]
    assert listed["ResourceType"] == "vpc" and listed["Association"]["TransitGatewayRouteTableId"] == default

    def search(table, **extra):
        filters = [{"Name": k, "Values": [v]} for k, v in extra.items()] or [{"Name": "state", "Values": ["active"]}]
        return ec2.search_transit_gateway_routes(TransitGatewayRouteTableId=table, Filters=filters)["Routes"]

    assert [(r["DestinationCidrBlock"], r["Type"]) for r in search(default)] == [("10.0.0.0/16", "propagated")]
    failing(ec2.delete_transit_gateway, "IncorrectState", TransitGatewayId=tgw)

    mine = ec2.create_transit_gateway_route_table(TransitGatewayId=tgw)["TransitGatewayRouteTable"]
    rtb = mine["TransitGatewayRouteTableId"]
    assert not mine["DefaultAssociationRouteTable"]
    failing(ec2.associate_transit_gateway_route_table, "Resource.AlreadyAssociated",
            TransitGatewayRouteTableId=rtb, TransitGatewayAttachmentId=att)
    ec2.disassociate_transit_gateway_route_table(TransitGatewayRouteTableId=default, TransitGatewayAttachmentId=att)
    ec2.associate_transit_gateway_route_table(TransitGatewayRouteTableId=rtb, TransitGatewayAttachmentId=att)
    assert ec2.get_transit_gateway_route_table_associations(
        TransitGatewayRouteTableId=rtb)["Associations"][0]["ResourceId"] == vpc
    ec2.enable_transit_gateway_route_table_propagation(TransitGatewayRouteTableId=rtb, TransitGatewayAttachmentId=att)
    failing(ec2.enable_transit_gateway_route_table_propagation, "TransitGatewayRouteTablePropagation.Duplicate",
            TransitGatewayRouteTableId=rtb, TransitGatewayAttachmentId=att)
    assert ec2.get_transit_gateway_route_table_propagations(
        TransitGatewayRouteTableId=rtb)["TransitGatewayRouteTablePropagations"]

    route = ec2.create_transit_gateway_route(TransitGatewayRouteTableId=rtb, DestinationCidrBlock="0.0.0.0/0",
                                             TransitGatewayAttachmentId=att)["Route"]
    assert route["Type"] == "static" and route["State"] == "active"
    ec2.create_transit_gateway_route(TransitGatewayRouteTableId=rtb, DestinationCidrBlock="10.9.0.0/16",
                                     Blackhole=True)
    failing(ec2.create_transit_gateway_route, "RouteAlreadyExists", TransitGatewayRouteTableId=rtb,
            DestinationCidrBlock="10.9.0.0/16", Blackhole=True)
    exact = search(rtb, **{"route-search.exact-match": "10.9.0.0/16"})
    assert exact[0]["State"] == "blackhole"
    longest = search(rtb, **{"route-search.longest-prefix-match": "10.0.1.7/32"})
    assert longest[0]["DestinationCidrBlock"] == "10.0.0.0/16"
    assert len(search(rtb, type="static")) == 2
    ec2.delete_transit_gateway_route(TransitGatewayRouteTableId=rtb, DestinationCidrBlock="10.9.0.0/16")
    failing(ec2.delete_transit_gateway_route, "InvalidRoute.NotFound", TransitGatewayRouteTableId=rtb,
            DestinationCidrBlock="10.9.0.0/16")
    ec2.disable_transit_gateway_route_table_propagation(TransitGatewayRouteTableId=rtb, TransitGatewayAttachmentId=att)
    failing(ec2.delete_transit_gateway_route_table, "IncorrectState", TransitGatewayRouteTableId=rtb)
    ec2.delete_transit_gateway_vpc_attachment(TransitGatewayAttachmentId=att)
    assert search(rtb, type="static")[0]["State"] == "blackhole"
    ec2.delete_transit_gateway_route_table(TransitGatewayRouteTableId=rtb)
    failing(ec2.delete_transit_gateway_route_table, "IncorrectState", TransitGatewayRouteTableId=default)
    ec2.delete_transit_gateway(TransitGatewayId=tgw)


def test_transit_gateway_vpn_and_peering(sandbox):
    ec2 = ec2_client(sandbox)
    west = ec2_client(sandbox, "us-west-2")
    tgw = ec2.create_transit_gateway()["TransitGateway"]["TransitGatewayId"]
    peer = west.create_transit_gateway()["TransitGateway"]["TransitGatewayId"]
    account = ec2.describe_transit_gateways()["TransitGateways"][0]["OwnerId"]
    cgw = ec2.create_customer_gateway(Type="ipsec.1", IpAddress="198.51.100.9")["CustomerGateway"]["CustomerGatewayId"]
    vpn = ec2.create_vpn_connection(CustomerGatewayId=cgw, Type="ipsec.1", TransitGatewayId=tgw)["VpnConnection"]
    attached = ec2.describe_transit_gateway_attachments(
        Filters=[{"Name": "resource-type", "Values": ["vpn"]}])["TransitGatewayAttachments"]
    assert attached[0]["ResourceId"] == vpn["VpnConnectionId"]
    ec2.delete_vpn_connection(VpnConnectionId=vpn["VpnConnectionId"])

    def request():
        return ec2.create_transit_gateway_peering_attachment(
            TransitGatewayId=tgw, PeerTransitGatewayId=peer, PeerAccountId=account,
            PeerRegion="us-west-2")["TransitGatewayPeeringAttachment"]

    first = request()
    att = first["TransitGatewayAttachmentId"]
    assert first["State"] == "pendingAcceptance"
    failing(ec2.accept_transit_gateway_peering_attachment, "OperationNotPermitted", TransitGatewayAttachmentId=att)
    assert west.describe_transit_gateway_peering_attachments(TransitGatewayAttachmentIds=[att])
    west.reject_transit_gateway_peering_attachment(TransitGatewayAttachmentId=att)
    att = request()["TransitGatewayAttachmentId"]
    accepted = west.accept_transit_gateway_peering_attachment(TransitGatewayAttachmentId=att)
    assert accepted["TransitGatewayPeeringAttachment"]["State"] == "available"
    for side, gateway in ((ec2, tgw), (west, peer)):
        mine = side.describe_transit_gateway_attachments(
            Filters=[{"Name": "transit-gateway-attachment-id", "Values": [att]}])["TransitGatewayAttachments"]
        assert mine[0]["TransitGatewayId"] == gateway and mine[0]["Association"]["State"] == "associated"
    table = ec2.describe_transit_gateways(TransitGatewayIds=[tgw])["TransitGateways"][0]["Options"][
        "AssociationDefaultRouteTableId"]
    ec2.create_transit_gateway_route(TransitGatewayRouteTableId=table, DestinationCidrBlock="10.8.0.0/16",
                                     TransitGatewayAttachmentId=att)
    gone = ec2.delete_transit_gateway_peering_attachment(TransitGatewayAttachmentId=att)
    assert gone["TransitGatewayPeeringAttachment"]["State"] == "deleting"
    ec2.delete_transit_gateway(TransitGatewayId=tgw)
    west.delete_transit_gateway(TransitGatewayId=peer)


def test_cidr_blocks_and_addresses(sandbox):
    ec2 = ec2_client(sandbox)
    made = ec2.create_vpc(CidrBlock="10.0.0.0/16", AmazonProvidedIpv6CidrBlock=True)["Vpc"]
    vpc, six = made["VpcId"], made["Ipv6CidrBlockAssociationSet"][0]["Ipv6CidrBlock"]
    assert six.endswith("::/56")
    subnet = ec2.create_subnet(VpcId=vpc, CidrBlock="10.0.1.0/24")["Subnet"]["SubnetId"]
    added = ec2.associate_vpc_cidr_block(VpcId=vpc, CidrBlock="10.1.0.0/16")["CidrBlockAssociation"]
    assert added["CidrBlockState"]["State"] == "associated"
    failing(ec2.associate_vpc_cidr_block, "InvalidVpc.Range", VpcId=vpc, CidrBlock="10.1.0.0/24")
    blocks = ec2.describe_vpcs(VpcIds=[vpc])["Vpcs"][0]["CidrBlockAssociationSet"]
    assert [b["CidrBlock"] for b in blocks] == ["10.0.0.0/16", "10.1.0.0/16"]
    failing(ec2.disassociate_vpc_cidr_block, "OperationNotPermitted", AssociationId=blocks[0]["AssociationId"])
    ec2.disassociate_vpc_cidr_block(AssociationId=added["AssociationId"])

    sub6 = six.replace("::/56", "::/64")
    link = ec2.associate_subnet_cidr_block(SubnetId=subnet, Ipv6CidrBlock=sub6)["Ipv6CidrBlockAssociation"]
    assert link["Ipv6CidrBlock"] == sub6
    described = ec2.describe_subnets(SubnetIds=[subnet])["Subnets"][0]["Ipv6CidrBlockAssociationSet"]
    assert described[0]["AssociationId"] == link["AssociationId"]
    failing(ec2.disassociate_vpc_cidr_block, "InvalidCidrBlock.InUse",
            AssociationId=made["Ipv6CidrBlockAssociationSet"][0]["AssociationId"])

    res = ec2.create_subnet_cidr_reservation(SubnetId=subnet, Cidr="10.0.1.0/28",
                                             ReservationType="explicit")["SubnetCidrReservation"]
    got = ec2.get_subnet_cidr_reservations(SubnetId=subnet)
    assert got["SubnetIpv4CidrReservations"][0]["Cidr"] == "10.0.1.0/28"

    eni = ec2.create_network_interface(SubnetId=subnet, PrivateIpAddress="10.0.1.40")["NetworkInterface"][
        "NetworkInterfaceId"]
    other = ec2.create_network_interface(SubnetId=subnet)["NetworkInterface"]["NetworkInterfaceId"]
    auto = ec2.assign_private_ip_addresses(NetworkInterfaceId=eni, SecondaryPrivateIpAddressCount=2)
    # The reserved block is never handed out.
    assert all(int(a["PrivateIpAddress"].split(".")[3]) >= 16 for a in auto["AssignedPrivateIpAddresses"])
    ec2.assign_private_ip_addresses(NetworkInterfaceId=eni, PrivateIpAddresses=["10.0.1.50"])
    failing(ec2.assign_private_ip_addresses, "InvalidIPAddress.InUse", NetworkInterfaceId=other,
            PrivateIpAddresses=["10.0.1.50"])
    ec2.assign_private_ip_addresses(NetworkInterfaceId=other, PrivateIpAddresses=["10.0.1.50"],
                                    AllowReassignment=True)
    ec2.unassign_private_ip_addresses(NetworkInterfaceId=other, PrivateIpAddresses=["10.0.1.50"])

    def addresses(key):
        return ec2.describe_network_interfaces(NetworkInterfaceIds=[eni])["NetworkInterfaces"][0][key]

    assert len(addresses("PrivateIpAddresses")) == 3
    ips = ec2.assign_ipv6_addresses(NetworkInterfaceId=eni, Ipv6AddressCount=2)["AssignedIpv6Addresses"]
    assert [a["Ipv6Address"] for a in addresses("Ipv6Addresses")] == ips
    ec2.unassign_ipv6_addresses(NetworkInterfaceId=eni, Ipv6Addresses=ips)
    ec2.disassociate_subnet_cidr_block(AssociationId=link["AssociationId"])
    ec2.delete_subnet_cidr_reservation(SubnetCidrReservationId=res["SubnetCidrReservationId"])
    assert ec2.modify_vpc_tenancy(VpcId=vpc, InstanceTenancy="default")["ReturnValue"]

    default = ec2.create_default_vpc()["Vpc"]
    assert default["IsDefault"] and default["CidrBlock"] == "172.31.0.0/16"
    failing(ec2.create_default_vpc, "DefaultVpcAlreadyExists")
    subnets = ec2.describe_subnets(Filters=[{"Name": "vpc-id", "Values": [default["VpcId"]]}])["Subnets"]
    assert len(subnets) == 3 and all(s["DefaultForAz"] for s in subnets)
    failing(ec2.create_default_subnet, "DefaultSubnetAlreadyExistsInAvailabilityZone", AvailabilityZone="us-east-1a")
    assert ec2.create_default_subnet(AvailabilityZone="us-east-1d")["Subnet"]["CidrBlock"] == "172.31.48.0/20"


def test_spot(sandbox):
    ec2 = ec2_client(sandbox)
    _, subnet = network(ec2)
    spec = {"ImageId": "ami-1", "InstanceType": "t3.micro", "SubnetId": subnet}
    low = ec2.request_spot_instances(SpotPrice="0.0001", LaunchSpecification=spec)["SpotInstanceRequests"][0]
    assert low["State"] == "open" and low["Status"]["Code"] == "price-too-low"
    made = ec2.request_spot_instances(Type="persistent", LaunchSpecification=spec)["SpotInstanceRequests"][0]
    sir, first = made["SpotInstanceRequestId"], made["InstanceId"]
    got = ec2.describe_instances(InstanceIds=[first])["Reservations"][0]["Instances"][0]
    assert got["InstanceLifecycle"] == "spot" and got["SpotInstanceRequestId"] == sir
    ec2.terminate_instances(InstanceIds=[first])
    again = ec2.describe_spot_instance_requests(SpotInstanceRequestIds=[sir])["SpotInstanceRequests"][0]
    assert again["State"] == "active" and again["InstanceId"] != first
    assert again["LaunchSpecification"]["ImageId"] == "ami-1"
    cancelled = ec2.cancel_spot_instance_requests(SpotInstanceRequestIds=[sir])["CancelledSpotInstanceRequests"]
    assert cancelled[0]["State"] == "cancelled" and state_of(ec2, again["InstanceId"]) == "running"
    prices = ec2.describe_spot_price_history(InstanceTypes=["t3.micro"])["SpotPriceHistory"]
    assert len(prices) == 3 and float(prices[0]["SpotPrice"]) > 0

    failing(ec2.describe_spot_datafeed_subscription, "InvalidSpotDatafeed.NotFound")
    ec2.create_spot_datafeed_subscription(Bucket="feed", Prefix="spot")
    assert ec2.describe_spot_datafeed_subscription()["SpotDatafeedSubscription"]["Bucket"] == "feed"
    ec2.delete_spot_datafeed_subscription()


def test_fleets(sandbox):
    ec2 = ec2_client(sandbox)
    _, subnet = network(ec2)
    role = "arn:aws:iam::000000000000:role/fleet"
    sfr = ec2.request_spot_fleet(SpotFleetRequestConfig={
        "TagSpecifications": [{"ResourceType": "spot-fleet-request", "Tags": [{"Key": "team", "Value": "a"}]}],
        "IamFleetRole": role, "TargetCapacity": 2,
        "LaunchSpecifications": [{"ImageId": "ami-1", "InstanceType": "t3.small", "SubnetId": subnet}],
    })["SpotFleetRequestId"]

    def instances():
        return ec2.describe_spot_fleet_instances(SpotFleetRequestId=sfr)["ActiveInstances"]

    assert len(instances()) == 2
    ec2.terminate_instances(InstanceIds=[instances()[0]["InstanceId"]])
    assert len(instances()) == 2
    ec2.modify_spot_fleet_request(SpotFleetRequestId=sfr, TargetCapacity=3)
    config = ec2.describe_spot_fleet_requests(SpotFleetRequestIds=[sfr])["SpotFleetRequestConfigs"][0]
    assert config["SpotFleetRequestState"] == "active" and config["ActivityStatus"] == "fulfilled"
    assert config["SpotFleetRequestConfig"]["TagSpecifications"][0]["Tags"] == [{"Key": "team", "Value": "a"}]
    assert config["SpotFleetRequestConfig"]["TargetCapacity"] == 3
    assert config["SpotFleetRequestConfig"]["FulfilledCapacity"] == 3
    assert config["SpotFleetRequestConfig"]["LaunchSpecifications"][0]["ImageId"] == "ami-1"
    running = [i["InstanceId"] for i in instances()]
    done = ec2.cancel_spot_fleet_requests(SpotFleetRequestIds=[sfr], TerminateInstances=True)
    assert done["SuccessfulFleetRequests"][0]["CurrentSpotFleetRequestState"] == "cancelled_terminating"
    assert {state_of(ec2, i) for i in running} == {"terminated"}

    template = ec2.create_launch_template(LaunchTemplateName="web", LaunchTemplateData={
        "ImageId": "ami-2", "InstanceType": "t3.micro"})["LaunchTemplate"]["LaunchTemplateId"]
    configs = [{"LaunchTemplateSpecification": {"LaunchTemplateId": template, "Version": "1"},
                "Overrides": [{"SubnetId": subnet}]}]
    fleet = ec2.create_fleet(LaunchTemplateConfigs=configs, Type="instant", TargetCapacitySpecification={
        "TotalTargetCapacity": 2, "DefaultTargetCapacityType": "spot"})
    assert sum(len(i["InstanceIds"]) for i in fleet["Instances"]) == 2
    kept = ec2.create_fleet(LaunchTemplateConfigs=configs, TargetCapacitySpecification={
        "TotalTargetCapacity": 1, "DefaultTargetCapacityType": "on-demand"})["FleetId"]
    described = ec2.describe_fleets(FleetIds=[kept])["Fleets"][0]
    assert described["FleetState"] == "active" and described["FulfilledCapacity"] == 1
    assert len(ec2.describe_fleet_instances(FleetId=kept)["ActiveInstances"]) == 1
    assert [f["FleetId"] for f in ec2.describe_fleets()["Fleets"]] == [kept]
    gone = ec2.delete_fleets(FleetIds=[kept, fleet["FleetId"]], TerminateInstances=True)
    assert len(gone["SuccessfulFleetDeletions"]) == 2


def test_endpoint_services(sandbox):
    ec2 = ec2_client(sandbox)
    names = ec2.describe_vpc_endpoint_services()["ServiceNames"]
    assert "com.amazonaws.us-east-1.s3" in names
    gateway = ec2.describe_vpc_endpoint_services(
        Filters=[{"Name": "service-type", "Values": ["Gateway"]}])["ServiceDetails"]
    assert len(gateway) == 2
    failing(ec2.describe_vpc_endpoint_services, "InvalidServiceName", ServiceNames=["com.amazonaws.nope"])
    lb = "arn:aws:elasticloadbalancing:us-east-1:000000000000:loadbalancer/net/a/1"
    service = ec2.create_vpc_endpoint_service_configuration(
        NetworkLoadBalancerArns=[lb], AcceptanceRequired=False)["ServiceConfiguration"]
    sid = service["ServiceId"]
    assert service["ServiceState"] == "Available" and service["ServiceName"].endswith(sid)
    ec2.modify_vpc_endpoint_service_configuration(ServiceId=sid, AcceptanceRequired=True)
    assert ec2.describe_vpc_endpoint_service_configurations(ServiceIds=[sid])["ServiceConfigurations"][0][
        "AcceptanceRequired"]
    principal = "arn:aws:iam::111122223333:root"
    ec2.modify_vpc_endpoint_service_permissions(ServiceId=sid, AddAllowedPrincipals=[principal])
    allowed = ec2.describe_vpc_endpoint_service_permissions(ServiceId=sid)["AllowedPrincipals"]
    assert allowed[0]["Principal"] == principal and allowed[0]["PrincipalType"] == "Account"
    ec2.modify_vpc_endpoint_service_permissions(ServiceId=sid, RemoveAllowedPrincipals=[principal])
    assert ec2.delete_vpc_endpoint_service_configurations(ServiceIds=[sid])["Unsuccessful"] == []


def test_ebs_and_snapshots(sandbox):
    ec2 = ec2_client(sandbox)
    assert not ec2.get_ebs_encryption_by_default()["EbsEncryptionByDefault"]
    assert ec2.enable_ebs_encryption_by_default()["EbsEncryptionByDefault"]
    assert ec2.modify_ebs_default_kms_key_id(KmsKeyId="alias/mine")["KmsKeyId"] == "alias/mine"
    volume = ec2.create_volume(AvailabilityZone="us-east-1a", Size=4)
    assert volume["Encrypted"] and volume["KmsKeyId"] == "alias/mine"
    assert not ec2.disable_ebs_encryption_by_default()["EbsEncryptionByDefault"]
    vid = ec2.create_volume(AvailabilityZone="us-east-1a", Size=4)["VolumeId"]
    ec2.modify_volume_attribute(VolumeId=vid, AutoEnableIO={"Value": True})
    ec2.enable_volume_io(VolumeId=vid)

    snap = ec2.create_snapshot(VolumeId=vid)["SnapshotId"]
    ec2.modify_snapshot_attribute(SnapshotId=snap, Attribute="createVolumePermission", OperationType="add",
                                  UserIds=["111122223333"])

    def permissions():
        return ec2.describe_snapshot_attribute(
            SnapshotId=snap, Attribute="createVolumePermission")["CreateVolumePermissions"]

    assert permissions() == [{"UserId": "111122223333"}]
    ec2.reset_snapshot_attribute(SnapshotId=snap, Attribute="createVolumePermission")
    assert permissions() == []
    west = ec2_client(sandbox, "us-west-2")
    copy = west.copy_snapshot(SourceRegion="us-east-1", SourceSnapshotId=snap, Description="copy")["SnapshotId"]
    assert west.describe_snapshots(SnapshotIds=[copy])["Snapshots"][0]["VolumeSize"] == 4
    failing(west.copy_snapshot, "InvalidSnapshot.NotFound", SourceRegion="us-east-1", SourceSnapshotId="snap-0")

    iid = instance(ec2)["InstanceId"]
    ec2.attach_volume(VolumeId=vid, InstanceId=iid, Device="/dev/sdf")
    made = ec2.create_snapshots(InstanceSpecification={"InstanceId": iid, "ExcludeBootVolume": True})["Snapshots"]
    assert [s["VolumeId"] for s in made] == [vid]


def test_profiles_hosts_and_instance_calls(sandbox):
    ec2 = ec2_client(sandbox)
    first = instance(ec2, IamInstanceProfile={"Name": "app"})
    iid = first["InstanceId"]
    assert first["IamInstanceProfile"]["Arn"].endswith(":instance-profile/app")
    found = ec2.describe_iam_instance_profile_associations(
        Filters=[{"Name": "instance-id", "Values": [iid]}])["IamInstanceProfileAssociations"]
    assoc = found[0]["AssociationId"]
    failing(ec2.associate_iam_instance_profile, "IncorrectState", InstanceId=iid, IamInstanceProfile={"Name": "b"})
    swapped = ec2.replace_iam_instance_profile_association(
        AssociationId=assoc, IamInstanceProfile={"Name": "b"})["IamInstanceProfileAssociation"]
    assert swapped["IamInstanceProfile"]["Arn"].endswith("/b")
    ec2.disassociate_iam_instance_profile(AssociationId=swapped["AssociationId"])
    assert ec2.describe_iam_instance_profile_associations()["IamInstanceProfileAssociations"] == []
    ec2.associate_iam_instance_profile(InstanceId=iid, IamInstanceProfile={"Name": "c"})

    host = ec2.allocate_hosts(AvailabilityZone="us-east-1a", InstanceType="m5.large", Quantity=1)["HostIds"][0]
    on_host = instance(ec2, Placement={"HostId": host})
    assert on_host["Placement"]["Tenancy"] == "host"
    described = ec2.describe_hosts(HostIds=[host])["Hosts"][0]
    assert described["Instances"][0]["InstanceId"] == on_host["InstanceId"]
    ec2.modify_hosts(HostIds=[host], AutoPlacement="on")
    assert ec2.release_hosts(HostIds=[host])["Unsuccessful"][0]["Error"]["Code"] == "Client.InvalidHost.Occupied"
    ec2.terminate_instances(InstanceIds=[on_host["InstanceId"]])
    assert ec2.release_hosts(HostIds=[host])["Successful"] == [host]

    vpc, _ = network(ec2)
    cagw = ec2.create_carrier_gateway(VpcId=vpc)["CarrierGateway"]["CarrierGatewayId"]
    assert ec2.describe_carrier_gateways()["CarrierGateways"][0]["VpcId"] == vpc
    ec2.delete_carrier_gateway(CarrierGatewayId=cagw)

    offering = ec2.describe_reserved_instances_offerings(InstanceType="t3.micro")["ReservedInstancesOfferings"][0]
    assert ec2.describe_reserved_instances()["ReservedInstances"] == []
    bought = ec2.purchase_reserved_instances_offering(
        ReservedInstancesOfferingId=offering["ReservedInstancesOfferingId"], InstanceCount=2)["ReservedInstancesId"]
    assert ec2.describe_reserved_instances(ReservedInstancesIds=[bought])["ReservedInstances"][0]["InstanceCount"] == 2

    assert ec2.get_console_output(InstanceId=iid)["InstanceId"] == iid
    assert ec2.get_password_data(InstanceId=iid)["PasswordData"] == ""
    assert ec2.get_instance_uefi_data(InstanceId=iid)["InstanceId"] == iid
    data = ec2.get_launch_template_data(InstanceId=iid)["LaunchTemplateData"]
    assert data["ImageId"] == "ami-1"
    options = ec2.modify_instance_metadata_options(
        InstanceId=iid, HttpTokens="optional", HttpPutResponseHopLimit=3)["InstanceMetadataOptions"]
    assert options["HttpTokens"] == "optional" and options["HttpPutResponseHopLimit"] == 3
    assert ec2.monitor_instances(InstanceIds=[iid])["InstanceMonitorings"][0]["Monitoring"]["State"] == "pending"
    ec2.unmonitor_instances(InstanceIds=[iid])


def test_rules_tables_and_attributes(sandbox):
    ec2 = ec2_client(sandbox)
    vpc, subnet = network(ec2)
    group = ec2.create_security_group(GroupName="web", Description="web", VpcId=vpc)["GroupId"]
    rule = ec2.authorize_security_group_ingress(GroupId=group, IpPermissions=[
        {"IpProtocol": "tcp", "FromPort": 80, "ToPort": 80, "IpRanges": [{"CidrIp": "10.0.0.0/8"}]}
    ])["SecurityGroupRules"][0]["SecurityGroupRuleId"]
    ec2.modify_security_group_rules(GroupId=group, SecurityGroupRules=[
        {"SecurityGroupRuleId": rule, "SecurityGroupRule": {
            "IpProtocol": "tcp", "FromPort": 443, "ToPort": 443, "CidrIpv4": "10.0.0.0/8"}}])

    def ingress():
        return ec2.describe_security_groups(GroupIds=[group])["SecurityGroups"][0]["IpPermissions"][0]

    assert ingress()["FromPort"] == 443
    ec2.update_security_group_rule_descriptions_ingress(
        GroupId=group, SecurityGroupRuleDescriptions=[{"SecurityGroupRuleId": rule, "Description": "tls"}])
    assert ingress()["IpRanges"][0]["Description"] == "tls"
    ec2.update_security_group_rule_descriptions_egress(GroupId=group, IpPermissions=[
        {"IpProtocol": "-1", "IpRanges": [{"CidrIp": "0.0.0.0/0", "Description": "out"}]}])
    egress = ec2.describe_security_groups(GroupIds=[group])["SecurityGroups"][0]["IpPermissionsEgress"]
    assert egress[0]["IpRanges"][0]["Description"] == "out"
    names = [g["GroupName"] for g in ec2.get_security_groups_for_vpc(VpcId=vpc)["SecurityGroupForVpcs"]]
    assert sorted(names) == ["default", "web"]

    one = ec2.create_route_table(VpcId=vpc)["RouteTable"]["RouteTableId"]
    two = ec2.create_route_table(VpcId=vpc)["RouteTable"]["RouteTableId"]
    link = ec2.associate_route_table(RouteTableId=one, SubnetId=subnet)["AssociationId"]
    new = ec2.replace_route_table_association(AssociationId=link, RouteTableId=two)["NewAssociationId"]
    moved = ec2.describe_route_tables(RouteTableIds=[two])["RouteTables"][0]["Associations"]
    assert moved[0]["RouteTableAssociationId"] == new and moved[0]["SubnetId"] == subnet

    eni = ec2.create_network_interface(SubnetId=subnet)["NetworkInterface"]["NetworkInterfaceId"]
    ec2.modify_network_interface_attribute(NetworkInterfaceId=eni, SourceDestCheck={"Value": False})
    ec2.reset_network_interface_attribute(NetworkInterfaceId=eni, SourceDestCheck="true")
    assert ec2.describe_network_interfaces(NetworkInterfaceIds=[eni])["NetworkInterfaces"][0]["SourceDestCheck"]

    iid = instance(ec2)["InstanceId"]
    image = ec2.create_image(InstanceId=iid, Name="copy")["ImageId"]
    ec2.modify_image_attribute(ImageId=image, LaunchPermission={"Add": [{"Group": "all"}]})
    ec2.reset_image_attribute(ImageId=image, Attribute="launchPermission")
    assert not ec2.describe_images(ImageIds=[image])["Images"][0]["Public"]

    assert ec2.get_managed_resource_visibility()["Visibility"]["DefaultVisibility"] == "visible"
    assert ec2.describe_vpc_classic_link(VpcIds=[vpc])["Vpcs"][0]["ClassicLinkEnabled"] is False
    assert ec2.describe_vpc_classic_link_dns_support(VpcIds=[vpc])["Vpcs"][0]["ClassicLinkDnsSupported"] is False
    for call in (ec2.enable_vpc_classic_link, ec2.disable_vpc_classic_link,
                 ec2.enable_vpc_classic_link_dns_support, ec2.disable_vpc_classic_link_dns_support):
        failing(call, "Unsupported", VpcId=vpc)
    failing(ec2.create_carrier_gateway, "DryRunOperation", VpcId=vpc, DryRun=True)
