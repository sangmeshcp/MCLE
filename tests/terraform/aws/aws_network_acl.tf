# verifies(L1): aws/ec2: CreateNetworkAcl, CreateNetworkAclEntry, ReplaceNetworkAclAssociation, DescribeNetworkAcls, DeleteNetworkAcl

resource "aws_vpc" "v" {
  cidr_block = "10.40.0.0/16"
}

resource "aws_subnet" "s" {
  vpc_id     = aws_vpc.v.id
  cidr_block = "10.40.1.0/24"
}

resource "aws_network_acl" "this" {
  vpc_id     = aws_vpc.v.id
  subnet_ids = [aws_subnet.s.id]

  ingress {
    protocol   = "tcp"
    rule_no    = 100
    action     = "allow"
    cidr_block = "0.0.0.0/0"
    from_port  = 443
    to_port    = 443
  }
  egress {
    protocol   = "-1"
    rule_no    = 100
    action     = "allow"
    cidr_block = "0.0.0.0/0"
    from_port  = 0
    to_port    = 0
  }
}

resource "aws_network_acl_rule" "r" {
  network_acl_id = aws_network_acl.other.id
  rule_number    = 200
  protocol       = "udp"
  rule_action    = "deny"
  cidr_block     = "10.0.0.0/8"
  from_port      = 53
  to_port        = 53
  egress         = true
}

resource "aws_network_acl" "other" {
  vpc_id = aws_vpc.v.id
}
