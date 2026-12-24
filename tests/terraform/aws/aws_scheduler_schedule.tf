# verifies(L1): aws/scheduler: CreateSchedule, GetSchedule, DeleteSchedule

resource "aws_sqs_queue" "target" {
  name = "mcle-tf-schedule-target"
}

resource "aws_scheduler_schedule" "this" {
  name                         = "mcle-tf-schedule"
  schedule_expression          = "cron(0 12 * * ? *)"
  schedule_expression_timezone = "UTC"

  flexible_time_window {
    mode = "OFF"
  }

  target {
    arn      = aws_sqs_queue.target.arn
    role_arn = "arn:aws:iam::000000000000:role/scheduler"
    input    = jsonencode({ hello = "world" })

    retry_policy {
      maximum_retry_attempts = 3
    }
  }
}
