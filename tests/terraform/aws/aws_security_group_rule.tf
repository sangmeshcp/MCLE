# verifies(L1): aws/ec2: AuthorizeSecurityGroupIngress, CreateSecurityGroup, CreateVpc, DeleteSecurityGroup, DeleteVpc, DescribeNetworkAcls, DescribeNetworkInterfaces, DescribeRouteTables, DescribeSecurityGroupRules, DescribeSecurityGroups, DescribeVpcAttribute, DescribeVpcs, RevokeSecurityGroupEgress, RevokeSecurityGroupIngress

resource "aws_vpc" "v" {
  cidr_block = "10.20.0.0/16"
}

resource "aws_security_group" "sg" {
  name   = "mcle-tf-rule-sg"
  vpc_id = aws_vpc.v.id
}

resource "aws_security_group_rule" "this" {
  type              = "ingress"
  from_port         = 22
  to_port           = 22
  protocol          = "tcp"
  cidr_blocks       = ["192.168.0.0/16"]
  security_group_id = aws_security_group.sg.id
}
