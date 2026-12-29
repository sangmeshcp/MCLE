# verifies(L1): aws/ses: CreateReceiptRuleSet, CreateReceiptRule, DescribeReceiptRule, DeleteReceiptRule, DeleteReceiptRuleSet, CreateReceiptFilter, ListReceiptFilters, DeleteReceiptFilter, CreateConfigurationSet, DescribeConfigurationSet, DeleteConfigurationSet, VerifyDomainDkim

resource "aws_ses_receipt_rule_set" "this" {
  rule_set_name = "mcle-tf"
}

resource "aws_ses_receipt_rule" "this" {
  name          = "mcle-tf"
  rule_set_name = aws_ses_receipt_rule_set.this.rule_set_name
  recipients    = ["x@example.com"]
  enabled       = true
  stop_action {
    scope    = "RuleSet"
    position = 1
  }
}

resource "aws_ses_receipt_filter" "this" {
  name   = "mcle-tf"
  cidr   = "10.0.0.1"
  policy = "Block"
}

resource "aws_ses_configuration_set" "this" {
  name = "mcle-tf-v1"
}

resource "aws_ses_domain_identity" "this" {
  domain = "mcle-tf-dkim.example.com"
}

resource "aws_ses_domain_dkim" "this" {
  domain = aws_ses_domain_identity.this.domain
}
