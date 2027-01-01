terraform {
  required_providers {
    aws = { source = "hashicorp/aws" }
  }
}

resource "aws_sqs_queue" "jobs" {
  name                       = "orders-jobs"
  visibility_timeout_seconds = 90
}

resource "aws_sns_topic" "events" {
  name = "orders-events-v2"
}

resource "aws_cloudwatch_log_group" "app" {
  name = "/orders/app"
}

resource "aws_sqs_queue" "failed" {
  name = "orders-failed"
}
