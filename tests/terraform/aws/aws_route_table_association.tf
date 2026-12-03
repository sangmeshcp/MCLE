# verifies(L1): aws/ec2: AssociateRouteTable, CreateRouteTable, CreateSubnet, CreateVpc, DeleteRouteTable, DeleteSubnet, DeleteVpc, DescribeNetworkAcls, DescribeNetworkInterfaces, DescribeRouteTables, DescribeSecurityGroups, DescribeSubnets, DescribeVpcAttribute, DescribeVpcs, DisassociateRouteTable

resource "aws_vpc" "v" {
  cidr_block = "10.20.0.0/16"
}

resource "aws_subnet" "s" {
  vpc_id     = aws_vpc.v.id
  cidr_block = "10.20.2.0/24"
}

resource "aws_route_table" "rt" {
  vpc_id = aws_vpc.v.id
}

resource "aws_route_table_association" "this" {
  subnet_id      = aws_subnet.s.id
  route_table_id = aws_route_table.rt.id
}
