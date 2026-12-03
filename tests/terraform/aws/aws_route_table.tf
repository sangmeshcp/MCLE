# verifies(L1): aws/ec2: CreateRouteTable, CreateVpc, DeleteRouteTable, DeleteVpc, DescribeNetworkAcls, DescribeRouteTables, DescribeSecurityGroups, DescribeVpcAttribute, DescribeVpcs

resource "aws_vpc" "v" {
  cidr_block = "10.20.0.0/16"
}

resource "aws_route_table" "this" {
  vpc_id = aws_vpc.v.id
  tags   = { Name = "mcle-tf-rt" }
}
