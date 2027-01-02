# verifies(L1): aws/cloudwatch: PutCompositeAlarm, DescribeAlarms, DeleteAlarms
resource "aws_cloudwatch_metric_alarm" "cpu" {
  alarm_name          = "tf-composite-cpu"
  comparison_operator = "GreaterThanThreshold"
  evaluation_periods  = 1
  metric_name         = "CPUUtilization"
  namespace           = "AWS/EC2"
  period              = 60
  statistic           = "Average"
  threshold           = 80
}

resource "aws_cloudwatch_composite_alarm" "test" {
  alarm_name        = "tf-composite"
  alarm_description = "rule over one metric alarm"
  alarm_rule        = "ALARM(${aws_cloudwatch_metric_alarm.cpu.alarm_name})"

  tags = {
    team = "a"
  }
}
