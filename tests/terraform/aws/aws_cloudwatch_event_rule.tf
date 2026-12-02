# verifies(L1): aws/events: DeleteRule, DescribeRule, ListTagsForResource, PutRule

resource "aws_cloudwatch_event_rule" "this" {
  name                = "mcle-tf-rule"
  schedule_expression = "rate(5 minutes)"
  tags                = { env = "test" }
}
