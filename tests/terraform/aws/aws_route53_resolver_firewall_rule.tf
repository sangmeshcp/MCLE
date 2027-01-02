# verifies(L1): aws/route53resolver: CreateFirewallDomainList, UpdateFirewallDomains, ListFirewallDomains
# verifies(L1): aws/route53resolver: CreateFirewallRuleGroup, CreateFirewallRule, ListFirewallRules
# verifies(L1): aws/route53resolver: AssociateFirewallRuleGroup, DisassociateFirewallRuleGroup
# verifies(L1): aws/route53resolver: UpdateFirewallConfig, UpdateResolverDnssecConfig

resource "aws_vpc" "this" {
  cidr_block = "10.0.0.0/16"
}

resource "aws_route53_resolver_firewall_domain_list" "this" {
  name    = "mcle-tf"
  domains = ["bad.example."]
}

resource "aws_route53_resolver_firewall_rule_group" "this" {
  name = "mcle-tf"
}

resource "aws_route53_resolver_firewall_rule" "this" {
  name                    = "mcle-tf"
  action                  = "BLOCK"
  block_response          = "NODATA"
  firewall_domain_list_id = aws_route53_resolver_firewall_domain_list.this.id
  firewall_rule_group_id  = aws_route53_resolver_firewall_rule_group.this.id
  priority                = 100
}

resource "aws_route53_resolver_firewall_rule_group_association" "this" {
  name                   = "mcle-tf"
  firewall_rule_group_id = aws_route53_resolver_firewall_rule_group.this.id
  priority               = 101
  vpc_id                 = aws_vpc.this.id
}

resource "aws_route53_resolver_firewall_config" "this" {
  resource_id        = aws_vpc.this.id
  firewall_fail_open = "ENABLED"
}

resource "aws_route53_resolver_dnssec_config" "this" {
  resource_id = aws_vpc.this.id
}
