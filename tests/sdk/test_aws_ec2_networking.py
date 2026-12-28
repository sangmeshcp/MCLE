# verifies(L2): aws/ec2: CreateNetworkAclEntry, ReplaceNetworkAclEntry, DeleteNetworkAclEntry, ReplaceNetworkAclAssociation
# verifies(L2): aws/ec2: CreateDhcpOptions, DescribeDhcpOptions, AssociateDhcpOptions, DeleteDhcpOptions
# verifies(L2): aws/ec2: CreateVpcPeeringConnection, AcceptVpcPeeringConnection, RejectVpcPeeringConnection, DeleteVpcPeeringConnection, ModifyVpcPeeringConnectionOptions, DescribeVpcPeeringConnections
# verifies(L2): aws/ec2: CreateFlowLogs, DescribeFlowLogs, DeleteFlowLogs, CreateEgressOnlyInternetGateway, DescribeEgressOnlyInternetGateways, DeleteEgressOnlyInternetGateway
# verifies(L2): aws/ec2: CreateNetworkInterface, DeleteNetworkInterface, AttachNetworkInterface, DetachNetworkInterface, ModifyNetworkInterfaceAttribute, DescribeNetworkInterfaceAttribute
# verifies(L2): aws/ec2: CreateManagedPrefixList, DescribeManagedPrefixLists, GetManagedPrefixListEntries, ModifyManagedPrefixList, DeleteManagedPrefixList, DescribeRegions, DescribeAccountAttributes
import json

import boto3
import pytest
from botocore.exceptions import ClientError

from conftest import start
from test_aws_cloudformation import client, code


def network(ec2, cidr="10.0.0.0/16"):
    vpc = ec2.create_vpc(CidrBlock=cidr)["Vpc"]["VpcId"]
    subnet = ec2.create_subnet(VpcId=vpc, CidrBlock=cidr.replace("0.0/16", "1.0/24"))["Subnet"]["SubnetId"]
    return vpc, subnet


def failing(call, expected, **kwargs):
    with pytest.raises(ClientError) as e:
        call(**kwargs)
    assert code(e) == expected, code(e)


def test_acls_and_dhcp(sandbox):
    url, sb = sandbox
    ec2 = client(url, "ec2", sb["access_key"])
    vpc, subnet = network(ec2)

    def acls(**kw):
        return ec2.describe_network_acls(**kw)["NetworkAcls"]

    default = acls(Filters=[{"Name": "association.subnet-id", "Values": [subnet]}])[0]
    assert default["IsDefault"] and default["VpcId"] == vpc
    acl = ec2.create_network_acl(VpcId=vpc)["NetworkAcl"]["NetworkAclId"]
    rule = dict(NetworkAclId=acl, RuleNumber=100, Protocol="6", RuleAction="allow", Egress=False,
                CidrBlock="0.0.0.0/0", PortRange={"From": 80, "To": 80})
    ec2.create_network_acl_entry(**rule)
    failing(ec2.create_network_acl_entry, "NetworkAclEntryAlreadyExists", **rule)
    ec2.replace_network_acl_entry(**{**rule, "RuleAction": "deny"})
    entry = [e for e in acls(NetworkAclIds=[acl])[0]["Entries"] if e["RuleNumber"] == 100][0]
    assert entry["RuleAction"] == "deny" and entry["PortRange"] == {"From": 80, "To": 80}
    found = acls(NetworkAclIds=[acl], Filters=[{"Name": "entry.rule-number", "Values": ["100"]},
                                               {"Name": "entry.egress", "Values": ["false"]}])
    assert len(found) == 1
    assert acls(Filters=[{"Name": "entry.rule-number", "Values": ["4242"]}]) == []
    new = ec2.replace_network_acl_association(
        AssociationId=default["Associations"][0]["NetworkAclAssociationId"], NetworkAclId=acl)["NewAssociationId"]
    assert acls(NetworkAclIds=[acl])[0]["Associations"][0]["NetworkAclAssociationId"] == new
    failing(ec2.delete_network_acl, "DependencyViolation", NetworkAclId=acl)
    ec2.delete_network_acl_entry(NetworkAclId=acl, RuleNumber=100, Egress=False)
    failing(ec2.delete_network_acl_entry, "InvalidNetworkAclEntry.NotFound", NetworkAclId=acl,
            RuleNumber=100, Egress=False)

    made = ec2.create_dhcp_options(DhcpConfigurations=[
        {"Key": "domain-name", "Values": ["example.internal"]},
        {"Key": "domain-name-servers", "Values": ["10.0.0.2", "AmazonProvidedDNS"]}])["DhcpOptions"]
    options = made["DhcpOptionsId"]
    ec2.associate_dhcp_options(DhcpOptionsId=options, VpcId=vpc)
    assert ec2.describe_vpcs(VpcIds=[vpc])["Vpcs"][0]["DhcpOptionsId"] == options
    got = ec2.describe_dhcp_options(DhcpOptionsIds=[options])["DhcpOptions"][0]
    assert [v["Value"] for v in got["DhcpConfigurations"][1]["Values"]] == ["10.0.0.2", "AmazonProvidedDNS"]
    failing(ec2.delete_dhcp_options, "DependencyViolation", DhcpOptionsId=options)
    ec2.associate_dhcp_options(DhcpOptionsId="default", VpcId=vpc)
    ec2.delete_dhcp_options(DhcpOptionsId=options)


def test_peering_flow_logs_and_interfaces(sandbox):
    url, sb = sandbox
    ec2 = client(url, "ec2", sb["access_key"])
    vpc, subnet = network(ec2)
    other = ec2.create_vpc(CidrBlock="10.1.0.0/16")["Vpc"]["VpcId"]
    pcx = ec2.create_vpc_peering_connection(VpcId=vpc, PeerVpcId=other)["VpcPeeringConnection"]
    assert pcx["Status"]["Code"] == "pending-acceptance"
    pid = pcx["VpcPeeringConnectionId"]
    ec2.accept_vpc_peering_connection(VpcPeeringConnectionId=pid)
    ec2.modify_vpc_peering_connection_options(
        VpcPeeringConnectionId=pid, RequesterPeeringConnectionOptions={"AllowDnsResolutionFromRemoteVpc": True})
    got = ec2.describe_vpc_peering_connections(Filters=[{"Name": "status-code", "Values": ["active"]}])
    assert got["VpcPeeringConnections"][0]["RequesterVpcInfo"]["PeeringOptions"]["AllowDnsResolutionFromRemoteVpc"]
    failing(ec2.reject_vpc_peering_connection, "InvalidStateTransition", VpcPeeringConnectionId=pid)
    ec2.delete_vpc_peering_connection(VpcPeeringConnectionId=pid)

    west = boto3.client("ec2", endpoint_url=url, region_name="us-west-2",
                        aws_access_key_id=sb["access_key"], aws_secret_access_key="test")
    far = west.create_vpc(CidrBlock="10.2.0.0/16")["Vpc"]["VpcId"]
    pid = ec2.create_vpc_peering_connection(VpcId=vpc, PeerVpcId=far, PeerRegion="us-west-2")[
        "VpcPeeringConnection"]["VpcPeeringConnectionId"]
    failing(ec2.accept_vpc_peering_connection, "OperationNotPermitted", VpcPeeringConnectionId=pid)
    west.accept_vpc_peering_connection(VpcPeeringConnectionId=pid)
    mine = ec2.describe_vpc_peering_connections(VpcPeeringConnectionIds=[pid])["VpcPeeringConnections"][0]
    assert mine["Status"]["Code"] == "active"

    made = ec2.create_flow_logs(ResourceIds=[vpc], ResourceType="VPC", TrafficType="ALL", LogGroupName="g",
                                DeliverLogsPermissionArn="arn:aws:iam::000000000000:role/r")
    assert made["Unsuccessful"] == []
    log = ec2.describe_flow_logs(Filters=[{"Name": "resource-id", "Values": [vpc]}])["FlowLogs"][0]
    assert log["FlowLogStatus"] == "ACTIVE" and log["LogGroupName"] == "g"
    failing(ec2.create_flow_logs, "InvalidParameter", ResourceIds=[vpc], ResourceType="VPC")
    ec2.delete_flow_logs(FlowLogIds=made["FlowLogIds"])

    gateway = ec2.create_egress_only_internet_gateway(VpcId=vpc)["EgressOnlyInternetGateway"]
    gid = gateway["EgressOnlyInternetGatewayId"]
    assert ec2.describe_egress_only_internet_gateways()["EgressOnlyInternetGateways"][0]["Attachments"]
    failing(ec2.delete_vpc, "DependencyViolation", VpcId=vpc)
    assert ec2.delete_egress_only_internet_gateway(EgressOnlyInternetGatewayId=gid)["ReturnCode"]

    group = ec2.create_security_group(GroupName="g", Description="d", VpcId=vpc)["GroupId"]
    eni = ec2.create_network_interface(SubnetId=subnet, Groups=[group], PrivateIpAddress="10.0.1.50",
                                       SecondaryPrivateIpAddressCount=1)["NetworkInterface"]
    assert eni["Status"] == "available" and len(eni["PrivateIpAddresses"]) == 2 and eni["Groups"][0]["GroupId"] == group
    eid = eni["NetworkInterfaceId"]
    instance = ec2.run_instances(ImageId="ami-12345678", MinCount=1, MaxCount=1, SubnetId=subnet)[
        "Instances"][0]["InstanceId"]
    attachment = ec2.attach_network_interface(NetworkInterfaceId=eid, InstanceId=instance,
                                              DeviceIndex=1)["AttachmentId"]
    interfaces = ec2.describe_instances(InstanceIds=[instance])["Reservations"][0]["Instances"][0][
        "NetworkInterfaces"]
    assert len(interfaces) == 2
    failing(ec2.delete_network_interface, "InvalidNetworkInterface.InUse", NetworkInterfaceId=eid)
    ec2.modify_network_interface_attribute(NetworkInterfaceId=eid, Description={"Value": "new"})
    ec2.modify_network_interface_attribute(NetworkInterfaceId=eid, SourceDestCheck={"Value": False})
    assert ec2.describe_network_interface_attribute(
        NetworkInterfaceId=eid, Attribute="description")["Description"]["Value"] == "new"
    primary = [n for n in interfaces if n["Attachment"]["DeviceIndex"] == 0][0]["Attachment"]["AttachmentId"]
    failing(ec2.detach_network_interface, "OperationNotPermitted", AttachmentId=primary)
    ec2.terminate_instances(InstanceIds=[instance])
    left = ec2.describe_network_interfaces(NetworkInterfaceIds=[eid])["NetworkInterfaces"][0]
    assert left["Status"] == "available" and "Attachment" not in left
    failing(ec2.detach_network_interface, "InvalidAttachmentID.NotFound", AttachmentId=attachment)
    ec2.delete_network_interface(NetworkInterfaceId=eid)


def test_prefix_lists_and_account(sandbox):
    url, sb = sandbox
    ec2 = client(url, "ec2", sb["access_key"])
    owned = ec2.describe_managed_prefix_lists(Filters=[
        {"Name": "prefix-list-name", "Values": ["com.amazonaws.global.cloudfront.origin-facing"]}])["PrefixLists"]
    assert owned[0]["OwnerId"] == "AWS"
    made = ec2.create_managed_prefix_list(PrefixListName="office", AddressFamily="IPv4", MaxEntries=2,
                                          Entries=[{"Cidr": "192.0.2.0/24", "Description": "a"}])["PrefixList"]
    pid = made["PrefixListId"]
    ec2.modify_managed_prefix_list(PrefixListId=pid, CurrentVersion=1, AddEntries=[{"Cidr": "198.51.100.0/24"}])
    entries = ec2.get_managed_prefix_list_entries(PrefixListId=pid)["Entries"]
    assert [e["Cidr"] for e in entries] == ["192.0.2.0/24", "198.51.100.0/24"]
    failing(ec2.modify_managed_prefix_list, "PrefixListVersionMismatch", PrefixListId=pid, CurrentVersion=1,
            RemoveEntries=[{"Cidr": "192.0.2.0/24"}])
    assert ec2.delete_managed_prefix_list(PrefixListId=pid)["PrefixList"]["State"] == "delete-complete"
    failing(ec2.get_managed_prefix_list_entries, "InvalidPrefixListID.NotFound", PrefixListId=pid)

    regions = ec2.describe_regions(RegionNames=["eu-west-1"])["Regions"]
    assert regions[0]["Endpoint"] == "ec2.eu-west-1.amazonaws.com"
    assert len(ec2.describe_regions()["Regions"]) > 10
    attributes = ec2.describe_account_attributes(AttributeNames=["default-vpc"])["AccountAttributes"]
    assert attributes[0]["AttributeValues"] == [{"AttributeValue": "none"}]


@pytest.fixture(scope="module")
def enforcing():
    yield from start({"MCLE_IAM": "enforce"})


def test_iam_enforce(enforcing):
    admin = client(enforcing, "ec2")
    vpc, subnet = network(admin)
    acl = admin.create_network_acl(VpcId=vpc)["NetworkAcl"]["NetworkAclId"]
    iam = client(enforcing, "iam")
    iam.create_user(UserName="u")
    key = iam.create_access_key(UserName="u")["AccessKey"]
    allowed = ["ec2:CreateNetworkAclEntry", "ec2:CreateDhcpOptions", "ec2:CreateNetworkInterface",
               "ec2:CreateVpcPeeringConnection", "ec2:CreateManagedPrefixList", "ec2:CreateFlowLogs"]
    iam.put_user_policy(UserName="u", PolicyName="p", PolicyDocument=json.dumps({
        "Version": "2012-10-17", "Statement": [{"Effect": "Allow", "Action": allowed, "Resource": "*"}]}))
    user = client(enforcing, "ec2", key["AccessKeyId"], key["SecretAccessKey"])
    user.create_network_acl_entry(NetworkAclId=acl, RuleNumber=1, Protocol="-1", RuleAction="allow",
                                  Egress=True, CidrBlock="0.0.0.0/0")
    options = user.create_dhcp_options(DhcpConfigurations=[{"Key": "domain-name", "Values": ["x"]}])[
        "DhcpOptions"]["DhcpOptionsId"]
    eni = user.create_network_interface(SubnetId=subnet)["NetworkInterface"]["NetworkInterfaceId"]
    pid = user.create_vpc_peering_connection(VpcId=vpc, PeerVpcId=vpc)[
        "VpcPeeringConnection"]["VpcPeeringConnectionId"]
    prefix = user.create_managed_prefix_list(PrefixListName="p", AddressFamily="IPv4", MaxEntries=1)[
        "PrefixList"]["PrefixListId"]
    # Passing a role to flow logs needs iam:PassRole as well.
    role = {"ResourceIds": [vpc], "ResourceType": "VPC", "LogGroupName": "g",
            "DeliverLogsPermissionArn": "arn:aws:iam::000000000000:role/r"}
    for call, kwargs in [
            (user.create_flow_logs, role),
            (user.delete_network_acl_entry, {"NetworkAclId": acl, "RuleNumber": 1, "Egress": True}),
            (user.delete_dhcp_options, {"DhcpOptionsId": options}),
            (user.associate_dhcp_options, {"DhcpOptionsId": options, "VpcId": vpc}),
            (user.delete_network_interface, {"NetworkInterfaceId": eni}),
            (user.accept_vpc_peering_connection, {"VpcPeeringConnectionId": pid}),
            (user.delete_managed_prefix_list, {"PrefixListId": prefix}),
            (user.create_egress_only_internet_gateway, {"VpcId": vpc})]:
        with pytest.raises(ClientError) as e:
            call(**kwargs)
        assert code(e) in ("UnauthorizedOperation", "AccessDenied", "AccessDeniedException"), call
