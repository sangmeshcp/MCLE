# verifies(L1): aws/ec2: AttachInternetGateway, CreateInternetGateway, CreateRoute, CreateRouteTable, CreateVpc, DeleteInternetGateway, DeleteRoute, DeleteRouteTable, DeleteVpc, DescribeInternetGateways, DescribeNetworkAcls, DescribeRouteTables, DescribeSecurityGroups, DescribeVpcAttribute, DescribeVpcs, DetachInternetGateway

resource "aws_vpc" "v" {
  cidr_block = "10.20.0.0/16"
}

resource "aws_internet_gateway" "igw" {
  vpc_id = aws_vpc.v.id
}

resource "aws_route_table" "rt" {
  vpc_id = aws_vpc.v.id
}

resource "aws_route" "this" {
  route_table_id         = aws_route_table.rt.id
  destination_cidr_block = "0.0.0.0/0"
  gateway_id             = aws_internet_gateway.igw.id
}
