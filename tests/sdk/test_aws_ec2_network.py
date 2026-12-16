# verifies(L2): aws/ec2: CreateLaunchTemplate, DescribeLaunchTemplates, CreateLaunchTemplateVersion, DescribeLaunchTemplateVersions, ModifyLaunchTemplate, DeleteLaunchTemplateVersions, DeleteLaunchTemplate
# verifies(L2): aws/ec2: CreateVpcEndpoint, DescribeVpcEndpoints, ModifyVpcEndpoint, DeleteVpcEndpoints, DescribePrefixLists
# verifies(L2): aws/ec2: CreateTransitGateway, DescribeTransitGateways, ModifyTransitGateway, DeleteTransitGateway
# verifies(L2): aws/ec2: CreateTransitGatewayVpcAttachment, DescribeTransitGatewayVpcAttachments, ModifyTransitGatewayVpcAttachment, DeleteTransitGatewayVpcAttachment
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


def test_launch_templates(ec2):
    lt = ec2.create_launch_template(LaunchTemplateName="web", LaunchTemplateData={"InstanceType": "t3.micro", "ImageId": "ami-12345678"})["LaunchTemplate"]
    lid = lt["LaunchTemplateId"]
    assert lt["LaunchTemplateName"] == "web" and lt["DefaultVersionNumber"] == 1 and lt["LatestVersionNumber"] == 1
    assert code(ec2.create_launch_template, LaunchTemplateName="web", LaunchTemplateData={}) == "InvalidLaunchTemplateName.AlreadyExistsException"
    assert [t["LaunchTemplateId"] for t in ec2.describe_launch_templates(LaunchTemplateNames=["web"])["LaunchTemplates"]] == [lid]

    v2 = ec2.create_launch_template_version(LaunchTemplateId=lid, SourceVersion="1", VersionDescription="bigger",
                                            LaunchTemplateData={"InstanceType": "t3.large"})["LaunchTemplateVersion"]
    assert v2["VersionNumber"] == 2 and v2["LaunchTemplateData"]["InstanceType"] == "t3.large"
    versions = ec2.describe_launch_template_versions(LaunchTemplateId=lid)["LaunchTemplateVersions"]
    assert sorted(v["VersionNumber"] for v in versions) == [1, 2]
    assert versions[0]["LaunchTemplateData"]["ImageId"] == "ami-12345678" or versions[1]["LaunchTemplateData"]["ImageId"] == "ami-12345678"

    ec2.modify_launch_template(LaunchTemplateId=lid, DefaultVersion="2")
    assert ec2.describe_launch_templates(LaunchTemplateIds=[lid])["LaunchTemplates"][0]["DefaultVersionNumber"] == 2
    ec2.modify_launch_template(LaunchTemplateId=lid, DefaultVersion="1")
    out = ec2.delete_launch_template_versions(LaunchTemplateId=lid, Versions=["2"])
    assert [v["VersionNumber"] for v in out["SuccessfullyDeletedLaunchTemplateVersions"]] == [2]
    assert [v["VersionNumber"] for v in ec2.describe_launch_template_versions(LaunchTemplateId=lid)["LaunchTemplateVersions"]] == [1]

    ec2.delete_launch_template(LaunchTemplateId=lid)
    assert code(ec2.describe_launch_templates, LaunchTemplateIds=[lid]) == "InvalidLaunchTemplateId.NotFound"


DEFAULT_POLICY = '{"Version":"2008-10-17","Statement":[{"Effect":"Allow","Principal":"*","Action":"*","Resource":"*"}]}'
POLICY = '{"Statement":[{"Effect":"Deny","Principal":"*","Action":"s3:DeleteObject","Resource":"*"}]}'


def test_vpc_endpoints(ec2):
    vpc = ec2.create_vpc(CidrBlock="10.0.0.0/16")["Vpc"]["VpcId"]
    rt = ec2.create_route_table(VpcId=vpc)["RouteTable"]["RouteTableId"]
    ep = ec2.create_vpc_endpoint(VpcId=vpc, ServiceName="com.amazonaws.us-east-1.s3", VpcEndpointType="Gateway", RouteTableIds=[rt], PolicyDocument=POLICY)["VpcEndpoint"]
    eid = ep["VpcEndpointId"]
    assert ep["VpcId"] == vpc and ep["ServiceName"] == "com.amazonaws.us-east-1.s3" and ep["State"] in ("pending", "available")
    assert [e["VpcEndpointId"] for e in ec2.describe_vpc_endpoints(VpcEndpointIds=[eid])["VpcEndpoints"]] == [eid]
    assert eid in [e["VpcEndpointId"] for e in ec2.describe_vpc_endpoints(Filters=[{"Name": "vpc-id", "Values": [vpc]}])["VpcEndpoints"]]
    assert ec2.describe_vpc_endpoints(VpcEndpointIds=[eid])["VpcEndpoints"][0]["PolicyDocument"] == POLICY
    ec2.modify_vpc_endpoint(VpcEndpointId=eid, ResetPolicy=True)
    assert ec2.describe_vpc_endpoints(VpcEndpointIds=[eid])["VpcEndpoints"][0]["PolicyDocument"] == DEFAULT_POLICY
    assert isinstance(ec2.describe_prefix_lists()["PrefixLists"], list)
    assert ec2.delete_vpc_endpoints(VpcEndpointIds=[eid])["Unsuccessful"] == []
    assert code(ec2.describe_vpc_endpoints, VpcEndpointIds=[eid]) == "InvalidVpcEndpointId.NotFound"


def test_ec2_transit_gateway_and_attachments(ec2):
    tgw = ec2.create_transit_gateway(Description="hub", TagSpecifications=[
        {"ResourceType": "transit-gateway", "Tags": [{"Key": "Name", "Value": "hub"}]}])["TransitGateway"]
    tid = tgw["TransitGatewayId"]
    assert tgw["Description"] == "hub" and tgw["State"] in ("pending", "available")
    assert [t["TransitGatewayId"] for t in ec2.describe_transit_gateways(TransitGatewayIds=[tid])["TransitGateways"]] == [tid]
    ec2.modify_transit_gateway(TransitGatewayId=tid, Description="core", Options={"DnsSupport": "disable"})
    got = ec2.describe_transit_gateways(TransitGatewayIds=[tid])["TransitGateways"][0]
    assert got["Description"] == "core" and got["Options"]["DnsSupport"] == "disable"

    vpc = ec2.create_vpc(CidrBlock="10.1.0.0/16")["Vpc"]["VpcId"]
    sub = ec2.create_subnet(VpcId=vpc, CidrBlock="10.1.1.0/24")["Subnet"]["SubnetId"]
    att = ec2.create_transit_gateway_vpc_attachment(TransitGatewayId=tid, VpcId=vpc, SubnetIds=[sub])["TransitGatewayVpcAttachment"]
    aid = att["TransitGatewayAttachmentId"]
    assert att["TransitGatewayId"] == tid and att["VpcId"] == vpc
    listed = ec2.describe_transit_gateway_vpc_attachments(Filters=[{"Name": "transit-gateway-id", "Values": [tid]}])["TransitGatewayVpcAttachments"]
    assert [a["TransitGatewayAttachmentId"] for a in listed] == [aid]
    ec2.modify_transit_gateway_vpc_attachment(TransitGatewayAttachmentId=aid, Options={"DnsSupport": "disable"})
    assert ec2.describe_transit_gateway_vpc_attachments(TransitGatewayAttachmentIds=[aid])["TransitGatewayVpcAttachments"][0]["Options"]["DnsSupport"] == "disable"
    ec2.delete_transit_gateway_vpc_attachment(TransitGatewayAttachmentId=aid)
    gone = ec2.describe_transit_gateway_vpc_attachments(TransitGatewayAttachmentIds=[aid])["TransitGatewayVpcAttachments"]
    assert not gone or gone[0]["State"] in ("deleting", "deleted")
    ec2.delete_transit_gateway(TransitGatewayId=tid)
    after = ec2.describe_transit_gateways(TransitGatewayIds=[tid])["TransitGateways"]
    assert not after or after[0]["State"] in ("deleting", "deleted")
