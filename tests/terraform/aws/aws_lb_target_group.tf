# verifies(L1): aws/ec2: CreateVpc, DeleteVpc, DescribeNetworkAcls, DescribeRouteTables, DescribeSecurityGroups, DescribeVpcAttribute, DescribeVpcs
# verifies(L1): aws/elbv2: CreateTargetGroup, DeleteTargetGroup, DescribeTags, DescribeTargetGroupAttributes, DescribeTargetGroups, ModifyTargetGroupAttributes

resource "aws_vpc" "v" {
  cidr_block = "10.31.0.0/16"
}

resource "aws_lb_target_group" "this" {
  name     = "mcle-tf-tg"
  port     = 80
  protocol = "HTTP"
  vpc_id   = aws_vpc.v.id
  tags     = { env = "test" }
}
