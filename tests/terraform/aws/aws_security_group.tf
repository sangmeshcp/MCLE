# verifies(L1): aws/ec2: AuthorizeSecurityGroupEgress, AuthorizeSecurityGroupIngress, CreateSecurityGroup, CreateVpc, DeleteSecurityGroup, DeleteVpc, DescribeNetworkAcls, DescribeNetworkInterfaces, DescribeRouteTables, DescribeSecurityGroups, DescribeVpcAttribute, DescribeVpcs, RevokeSecurityGroupEgress

resource "aws_vpc" "v" {
  cidr_block = "10.20.0.0/16"
}

resource "aws_security_group" "this" {
  name        = "mcle-tf-sg"
  description = "test"
  vpc_id      = aws_vpc.v.id

  ingress {
    from_port   = 443
    to_port     = 443
    protocol    = "tcp"
    cidr_blocks = ["10.0.0.0/8"]
  }

  egress {
    from_port   = 0
    to_port     = 0
    protocol    = "-1"
    cidr_blocks = ["0.0.0.0/0"]
  }

  tags = { Name = "mcle-tf-sg" }
}
