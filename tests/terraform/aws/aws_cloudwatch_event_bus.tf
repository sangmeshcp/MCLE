# verifies(L1): aws/events: CreateEventBus, DescribeEventBus, DeleteEventBus, PutRule, PutTargets, RemoveTargets, DeleteRule

resource "aws_cloudwatch_event_bus" "this" {
  name        = "mcle-tf-bus"
  description = "orders"
  tags        = { team = "a" }
}

resource "aws_cloudwatch_event_rule" "r" {
  name           = "mcle-tf-bus-rule"
  event_bus_name = aws_cloudwatch_event_bus.this.name
  event_pattern  = jsonencode({ source = ["shop"] })
}

resource "aws_sqs_queue" "q" {
  name = "mcle-tf-bus-queue"
}

resource "aws_cloudwatch_event_target" "t" {
  rule           = aws_cloudwatch_event_rule.r.name
  event_bus_name = aws_cloudwatch_event_bus.this.name
  target_id      = "q"
  arn            = aws_sqs_queue.q.arn
}
