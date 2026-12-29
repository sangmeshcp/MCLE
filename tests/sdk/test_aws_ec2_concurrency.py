# verifies(L2): aws/ec2: AssociateRouteTable, DisassociateRouteTable, CreateVpc, DeleteVpc
"""Terraform changes a VPC's parts at the same time; none of the changes may be lost."""
from concurrent.futures import ThreadPoolExecutor

import boto3


def client(mcle, sandbox):
    return boto3.client("ec2", endpoint_url=mcle, region_name="us-east-1",
                        aws_access_key_id=sandbox, aws_secret_access_key="x")


def test_concurrent_changes(mcle):
    ec2 = client(mcle, "test")
    with ThreadPoolExecutor(8) as pool:
        def each(f, items):
            return list(pool.map(f, items))

        for _ in range(10):
            vpcs = each(lambda n: ec2.create_vpc(CidrBlock=f"10.{n}.0.0/16")["Vpc"]["VpcId"], range(60, 68))
            vpc = vpcs[0]
            subnets = each(lambda n: ec2.create_subnet(VpcId=vpc, CidrBlock=f"10.60.{n}.0/24")["Subnet"]["SubnetId"], range(8))
            table = ec2.create_route_table(VpcId=vpc)["RouteTable"]["RouteTableId"]
            made = each(lambda s: ec2.associate_route_table(RouteTableId=table, SubnetId=s)["AssociationId"], subnets)
            kept = ec2.describe_route_tables(RouteTableIds=[table])["RouteTables"][0]["Associations"]
            assert {a["RouteTableAssociationId"] for a in kept} == set(made)
            each(lambda a: ec2.disassociate_route_table(AssociationId=a), made)
            ec2.delete_route_table(RouteTableId=table)
            each(lambda s: ec2.delete_subnet(SubnetId=s), subnets)
            # Defaults made twice would leave a set that blocks the delete.
            each(lambda v: ec2.delete_vpc(VpcId=v), vpcs)
