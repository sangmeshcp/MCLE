# verifies(L2): aws/ec2: AllocateAddress, DescribeAddresses, AssociateAddress, DisassociateAddress, ReleaseAddress, DescribeAddressesAttribute
# verifies(L2): aws/ec2: CreateNatGateway, DescribeNatGateways, DeleteNatGateway
# verifies(L2): aws/ec2: RunInstances, DescribeInstances, TerminateInstances, DescribeInstanceAttribute, DescribeInstanceCreditSpecifications, DescribeInstanceTypes
import boto3
import pytest
from botocore.exceptions import ClientError


@pytest.fixture
def ec2(sandbox):
    url, sb = sandbox
    return boto3.client("ec2", endpoint_url=url, region_name="us-east-1",
                        aws_access_key_id=sb["access_key"], aws_secret_access_key="x")


def network(ec2):
    vpc = ec2.create_vpc(CidrBlock="10.0.0.0/16")["Vpc"]["VpcId"]
    subnet = ec2.create_subnet(VpcId=vpc, CidrBlock="10.0.1.0/24")["Subnet"]["SubnetId"]
    return vpc, subnet


def test_addresses(ec2):
    alloc = ec2.allocate_address(Domain="vpc")
    aid, ip = alloc["AllocationId"], alloc["PublicIp"]
    assert alloc["Domain"] == "vpc" and ip
    assert [a["AllocationId"] for a in ec2.describe_addresses(AllocationIds=[aid])["Addresses"]] == [aid]
    assert aid in [a["AllocationId"] for a in ec2.describe_addresses(PublicIps=[ip])["Addresses"]]
    vpc, subnet = network(ec2)
    inst = ec2.run_instances(ImageId="ami-12345678", MinCount=1, MaxCount=1, SubnetId=subnet)["Instances"][0]["InstanceId"]
    assoc = ec2.associate_address(AllocationId=aid, InstanceId=inst)["AssociationId"]
    got = ec2.describe_addresses(AllocationIds=[aid])["Addresses"][0]
    assert got["AssociationId"] == assoc and got["InstanceId"] == inst
    assert ec2.describe_addresses_attribute(AllocationIds=[aid])["Addresses"][0]["AllocationId"] == aid
    ec2.disassociate_address(AssociationId=assoc)
    assert "AssociationId" not in ec2.describe_addresses(AllocationIds=[aid])["Addresses"][0]
    ec2.release_address(AllocationId=aid)
    with pytest.raises(ClientError) as e:
        ec2.describe_addresses(AllocationIds=[aid])
    assert e.value.response["Error"]["Code"] == "InvalidAllocationID.NotFound"


def test_nat_gateway(ec2):
    vpc, subnet = network(ec2)
    aid = ec2.allocate_address(Domain="vpc")["AllocationId"]
    nat = ec2.create_nat_gateway(SubnetId=subnet, AllocationId=aid)["NatGateway"]
    assert nat["SubnetId"] == subnet and nat["VpcId"] == vpc
    got = ec2.describe_nat_gateways(NatGatewayIds=[nat["NatGatewayId"]])["NatGateways"][0]
    assert got["State"] in ("pending", "available")
    assert nat["NatGatewayId"] in [n["NatGatewayId"] for n in ec2.describe_nat_gateways(Filters=[{"Name": "vpc-id", "Values": [vpc]}])["NatGateways"]]
    ec2.delete_nat_gateway(NatGatewayId=nat["NatGatewayId"])
    after = ec2.describe_nat_gateways(NatGatewayIds=[nat["NatGatewayId"]])["NatGateways"]
    assert after[0]["State"] == "deleted"


def test_instances(ec2):
    vpc, subnet = network(ec2)
    res = ec2.run_instances(ImageId="ami-12345678", InstanceType="t3.micro", MinCount=2, MaxCount=2, SubnetId=subnet,
                            TagSpecifications=[{"ResourceType": "instance", "Tags": [{"Key": "Name", "Value": "web"}]}])
    ids = [i["InstanceId"] for i in res["Instances"]]
    assert len(ids) == 2 and all(i["State"]["Name"] in ("pending", "running") for i in res["Instances"])
    got = ec2.describe_instances(InstanceIds=ids)["Reservations"]
    assert sorted(i["InstanceId"] for r in got for i in r["Instances"]) == sorted(ids)
    tagged = ec2.describe_instances(Filters=[{"Name": "tag:Name", "Values": ["web"]}])["Reservations"]
    assert len([i for r in tagged for i in r["Instances"]]) == 2
    assert ec2.describe_instance_attribute(InstanceId=ids[0], Attribute="instanceType")["InstanceType"]["Value"] == "t3.micro"
    credits = ec2.describe_instance_credit_specifications(InstanceIds=[ids[0]])["InstanceCreditSpecifications"]
    assert credits[0]["InstanceId"] == ids[0]
    types = ec2.describe_instance_types(InstanceTypes=["t3.micro"])["InstanceTypes"]
    assert types[0]["InstanceType"] == "t3.micro"

    out = ec2.terminate_instances(InstanceIds=ids[:1])["TerminatingInstances"][0]
    assert out["InstanceId"] == ids[0] and out["CurrentState"]["Name"] in ("shutting-down", "terminated")
    with pytest.raises(ClientError) as e:
        ec2.describe_instances(InstanceIds=["i-00000000000000000"])
    assert e.value.response["Error"]["Code"] == "InvalidInstanceID.NotFound"
