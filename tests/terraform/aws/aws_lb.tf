# verifies(L1): aws/ec2: CreateSubnet, CreateVpc, DeleteSubnet, DeleteVpc, DescribeNetworkAcls, DescribeNetworkInterfaces, DescribeRouteTables, DescribeSecurityGroups, DescribeSubnets, DescribeVpcAttribute, DescribeVpcs
# verifies(L1): aws/elbv2: CreateLoadBalancer, DeleteLoadBalancer, DescribeLoadBalancerAttributes, DescribeLoadBalancers, DescribeTags, ModifyLoadBalancerAttributes

resource "aws_vpc" "v" {
  cidr_block = "10.30.0.0/16"
}

resource "aws_subnet" "a" {
  vpc_id            = aws_vpc.v.id
  cidr_block        = "10.30.1.0/24"
  availability_zone = "us-east-1a"
}

resource "aws_subnet" "b" {
  vpc_id            = aws_vpc.v.id
  cidr_block        = "10.30.2.0/24"
  availability_zone = "us-east-1b"
}

resource "aws_lb" "this" {
  name               = "mcle-tf-lb"
  internal           = true
  load_balancer_type = "application"
  subnets            = [aws_subnet.a.id, aws_subnet.b.id]
  tags               = { env = "test" }
}
