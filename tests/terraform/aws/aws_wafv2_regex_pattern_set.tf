# verifies(L1): aws/wafv2: CreateRegexPatternSet, GetRegexPatternSet, DeleteRegexPatternSet

resource "aws_wafv2_regex_pattern_set" "this" {
  name  = "mcle-bad-agents"
  scope = "REGIONAL"

  regular_expression {
    regex_string = "^curl/.*"
  }
  regular_expression {
    regex_string = "^python-requests/.*"
  }
}
