# verifies(L2): aws/swf: RegisterDomain, DescribeDomain, DeprecateDomain, ListTagsForResource

resource "aws_swf_domain" "this" {
  name                                        = "mcle-tf-domain"
  description                                 = "terraform"
  workflow_execution_retention_period_in_days = "7"
  tags                                        = { env = "test" }
}
