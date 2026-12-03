# verifies(L1): aws/logs: CreateLogGroup, DeleteLogGroup, DescribeLogGroups, ListTagsForResource, PutRetentionPolicy

resource "aws_cloudwatch_log_group" "this" {
  name              = "/mcle/tf/logs"
  retention_in_days = 14
  tags              = { env = "test" }
}
