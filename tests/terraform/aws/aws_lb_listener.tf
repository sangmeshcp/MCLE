# verifies(L1): aws/ec2: CreateSubnet, CreateVpc, DeleteSubnet, DeleteVpc, DescribeNetworkAcls, DescribeNetworkInterfaces, DescribeRouteTables, DescribeSecurityGroups, DescribeSubnets, DescribeVpcAttribute, DescribeVpcs
# verifies(L1): aws/elbv2: CreateListener, CreateLoadBalancer, CreateTargetGroup, DeleteListener, DeleteLoadBalancer, DeleteTargetGroup, DescribeListenerAttributes, DescribeListeners, DescribeLoadBalancerAttributes, DescribeLoadBalancers, DescribeTags, DescribeTargetGroupAttributes, DescribeTargetGroups, ModifyLoadBalancerAttributes, ModifyTargetGroupAttributes

resource "aws_vpc" "v" {
  cidr_block = "10.32.0.0/16"
}

resource "aws_subnet" "a" {
  vpc_id            = aws_vpc.v.id
  cidr_block        = "10.32.1.0/24"
  availability_zone = "us-east-1a"
}

resource "aws_subnet" "b" {
  vpc_id            = aws_vpc.v.id
  cidr_block        = "10.32.2.0/24"
  availability_zone = "us-east-1b"
}

resource "aws_lb" "lb" {
  name     = "mcle-tf-lst"
  internal = true
  subnets  = [aws_subnet.a.id, aws_subnet.b.id]
}

resource "aws_lb_target_group" "tg" {
  name     = "mcle-tf-lst"
  port     = 80
  protocol = "HTTP"
  vpc_id   = aws_vpc.v.id
}

resource "aws_lb_listener" "this" {
  load_balancer_arn = aws_lb.lb.arn
  port              = 80
  protocol          = "HTTP"

  default_action {
    type             = "forward"
    target_group_arn = aws_lb_target_group.tg.arn
  }
}
