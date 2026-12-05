# verifies(L1): aws/wafv2: CreateRuleGroup, GetRuleGroup, DeleteRuleGroup

resource "aws_wafv2_rule_group" "this" {
  name     = "mcle-rules"
  scope    = "REGIONAL"
  capacity = 10

  rule {
    name     = "block-admin"
    priority = 1

    action {
      block {}
    }

    statement {
      byte_match_statement {
        search_string         = "/admin"
        positional_constraint = "STARTS_WITH"
        field_to_match {
          uri_path {}
        }
        text_transformation {
          priority = 0
          type     = "LOWERCASE"
        }
      }
    }

    visibility_config {
      cloudwatch_metrics_enabled = false
      metric_name                = "block-admin"
      sampled_requests_enabled   = false
    }
  }

  visibility_config {
    cloudwatch_metrics_enabled = false
    metric_name                = "mcle-rules"
    sampled_requests_enabled   = false
  }
}
