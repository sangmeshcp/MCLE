# verifies(L1): aws/route53resolver: CreateResolverEndpoint, GetResolverEndpoint, DeleteResolverEndpoint
# verifies(L1): aws/route53resolver: ListResolverEndpointIpAddresses, ListTagsForResource
# verifies(L1): aws/route53resolver: CreateResolverRule, GetResolverRule, DeleteResolverRule
# verifies(L1): aws/route53resolver: AssociateResolverRule, GetResolverRuleAssociation, DisassociateResolverRule

resource "aws_vpc" "this" {
  cidr_block = "10.0.0.0/16"
}

resource "aws_subnet" "this" {
  count      = 2
  vpc_id     = aws_vpc.this.id
  cidr_block = "10.0.${count.index}.0/24"
}

resource "aws_security_group" "this" {
  name   = "mcle-tf-resolver"
  vpc_id = aws_vpc.this.id
}

resource "aws_route53_resolver_endpoint" "this" {
  name               = "mcle-tf"
  direction          = "OUTBOUND"
  security_group_ids = [aws_security_group.this.id]

  ip_address {
    subnet_id = aws_subnet.this[0].id
  }
  ip_address {
    subnet_id = aws_subnet.this[1].id
  }

  tags = { env = "test" }
}

resource "aws_route53_resolver_rule" "this" {
  name                 = "mcle-tf"
  domain_name          = "corp.example"
  rule_type            = "FORWARD"
  resolver_endpoint_id = aws_route53_resolver_endpoint.this.id

  target_ip {
    ip = "192.0.2.10"
  }
}

resource "aws_route53_resolver_rule_association" "this" {
  resolver_rule_id = aws_route53_resolver_rule.this.id
  vpc_id           = aws_vpc.this.id
}
