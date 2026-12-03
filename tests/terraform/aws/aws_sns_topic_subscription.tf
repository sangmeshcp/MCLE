# verifies(L1): aws/sns: CreateTopic, DeleteTopic, GetSubscriptionAttributes, GetTopicAttributes, ListSubscriptionsByTopic, ListTagsForResource, SetTopicAttributes, Subscribe, Unsubscribe
# verifies(L1): aws/sqs: CreateQueue, DeleteQueue, GetQueueAttributes, ListQueueTags

resource "aws_sns_topic" "t" {
  name = "mcle-tf-sub-topic"
}

resource "aws_sqs_queue" "q" {
  name = "mcle-tf-sub-queue"
}

resource "aws_sns_topic_subscription" "this" {
  topic_arn            = aws_sns_topic.t.arn
  protocol             = "sqs"
  endpoint             = aws_sqs_queue.q.arn
  raw_message_delivery = true
}
