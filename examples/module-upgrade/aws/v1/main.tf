terraform {
  required_providers {
    aws = { source = "hashicorp/aws" }
  }
}

resource "aws_sqs_queue" "jobs" {
  name                       = "orders-jobs"
  visibility_timeout_seconds = 30
}

resource "aws_sns_topic" "events" {
  name = "orders-events"
}

resource "aws_cloudwatch_log_group" "app" {
  name = "/orders/app"
}

resource "aws_ssm_parameter" "mode" {
  name  = "/orders/mode"
  type  = "String"
  value = "poll"
}
