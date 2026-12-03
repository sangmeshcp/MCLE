# verifies(L1): aws/cloudwatch: DeleteAlarms, DescribeAlarms, ListTagsForResource, PutMetricAlarm

resource "aws_cloudwatch_metric_alarm" "this" {
  alarm_name          = "mcle-tf-alarm"
  comparison_operator = "GreaterThanOrEqualToThreshold"
  evaluation_periods  = 2
  metric_name         = "CPUUtilization"
  namespace           = "AWS/EC2"
  period              = 120
  statistic           = "Average"
  threshold           = 80
  alarm_description   = "mcle"
  tags                = { env = "test" }
}
