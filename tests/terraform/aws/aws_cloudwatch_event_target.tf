# verifies(L1): aws/events: DeleteRule, DescribeRule, ListTagsForResource, ListTargetsByRule, PutRule, PutTargets, RemoveTargets
# verifies(L1): aws/sqs: CreateQueue, DeleteQueue, GetQueueAttributes, ListQueueTags

resource "aws_cloudwatch_event_rule" "r" {
  name          = "mcle-tf-target-rule"
  event_pattern = jsonencode({ source = ["mcle.test"] })
}

resource "aws_sqs_queue" "q" {
  name = "mcle-tf-events"
}

resource "aws_cloudwatch_event_target" "this" {
  rule      = aws_cloudwatch_event_rule.r.name
  target_id = "queue"
  arn       = aws_sqs_queue.q.arn
}
