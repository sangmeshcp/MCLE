# verifies(L1): aws/ec2: AllocateAddress, AttachInternetGateway, CreateInternetGateway, CreateNatGateway, CreateSubnet, CreateVpc, DeleteInternetGateway, DeleteNatGateway, DeleteSubnet, DeleteVpc, DescribeAddresses, DescribeAddressesAttribute, DescribeInternetGateways, DescribeNatGateways, DescribeNetworkAcls, DescribeNetworkInterfaces, DescribeRouteTables, DescribeSecurityGroups, DescribeSubnets, DescribeVpcAttribute, DescribeVpcs, DetachInternetGateway, ReleaseAddress

resource "aws_vpc" "v" {
  cidr_block = "10.20.0.0/16"
}

resource "aws_subnet" "s" {
  vpc_id     = aws_vpc.v.id
  cidr_block = "10.20.3.0/24"
}

resource "aws_internet_gateway" "igw" {
  vpc_id = aws_vpc.v.id
}

resource "aws_eip" "e" {
  domain = "vpc"
}

resource "aws_nat_gateway" "this" {
  allocation_id = aws_eip.e.id
  subnet_id     = aws_subnet.s.id
  depends_on    = [aws_internet_gateway.igw]
}
