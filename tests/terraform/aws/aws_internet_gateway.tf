# verifies(L1): aws/ec2: AttachInternetGateway, CreateInternetGateway, CreateVpc, DeleteInternetGateway, DeleteVpc, DescribeInternetGateways, DescribeNetworkAcls, DescribeRouteTables, DescribeSecurityGroups, DescribeVpcAttribute, DescribeVpcs, DetachInternetGateway

resource "aws_vpc" "v" {
  cidr_block = "10.20.0.0/16"
}

resource "aws_internet_gateway" "this" {
  vpc_id = aws_vpc.v.id
  tags   = { Name = "mcle-tf-igw" }
}
