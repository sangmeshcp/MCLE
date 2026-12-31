# verifies(L1): aws/xray: CreateSamplingRule, GetSamplingRules, DeleteSamplingRule, ListTagsForResource

resource "aws_xray_sampling_rule" "this" {
  rule_name      = "mcle-tf"
  priority       = 100
  version        = 1
  reservoir_size = 1
  fixed_rate     = 0.05
  url_path       = "*"
  host           = "*"
  http_method    = "*"
  service_type   = "*"
  service_name   = "*"
  resource_arn   = "*"

  attributes = {
    tenant = "a"
  }

  tags = { env = "test" }
}
