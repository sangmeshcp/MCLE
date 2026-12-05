# verifies(L1): aws/logs: PutMetricFilter, DescribeMetricFilters, DeleteMetricFilter

resource "aws_cloudwatch_log_group" "app" {
  name              = "/mcle/app"
  retention_in_days = 7
}

resource "aws_cloudwatch_log_metric_filter" "errors" {
  name           = "error-count"
  log_group_name = aws_cloudwatch_log_group.app.name
  pattern        = "ERROR"

  metric_transformation {
    name          = "ErrorCount"
    namespace     = "MCLE/App"
    value         = "1"
    default_value = "0"
    unit          = "Count"
  }
}

resource "aws_cloudwatch_log_metric_filter" "latency" {
  name           = "latency"
  log_group_name = aws_cloudwatch_log_group.app.name
  pattern        = "{ $.latency = * }"

  metric_transformation {
    name      = "Latency"
    namespace = "MCLE/App"
    value     = "$.latency"
    dimensions = {
      Route = "$.route"
    }
  }
}
