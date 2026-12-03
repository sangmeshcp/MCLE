# verifies(L1): aws/ec2: CreateVpc, DeleteVpc, DescribeNetworkAcls, DescribeRouteTables, DescribeSecurityGroups, DescribeVpcAttribute, DescribeVpcs, ModifyVpcAttribute

resource "aws_vpc" "this" {
  cidr_block           = "10.10.0.0/16"
  enable_dns_hostnames = true
  tags                 = { Name = "mcle-tf-vpc" }
}
