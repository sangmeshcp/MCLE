# verifies(L2): aws/costexplorer: CreateAnomalyMonitor, GetAnomalyMonitors, DeleteAnomalyMonitor, CreateAnomalySubscription, GetAnomalySubscriptions, DeleteAnomalySubscription

resource "aws_ce_anomaly_monitor" "this" {
  name              = "mcle-tf-monitor"
  monitor_type      = "DIMENSIONAL"
  monitor_dimension = "SERVICE"
}

resource "aws_ce_anomaly_subscription" "this" {
  name             = "mcle-tf-subscription"
  frequency        = "DAILY"
  monitor_arn_list = [aws_ce_anomaly_monitor.this.arn]

  subscriber {
    type    = "EMAIL"
    address = "ops@example.com"
  }

  threshold_expression {
    dimension {
      key           = "ANOMALY_TOTAL_IMPACT_ABSOLUTE"
      values        = ["100"]
      match_options = ["GREATER_THAN_OR_EQUAL"]
    }
  }
}
