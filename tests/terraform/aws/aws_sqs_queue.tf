# verifies(L1): aws/sqs: CreateQueue, DeleteQueue, GetQueueAttributes, ListQueueTags

resource "aws_sqs_queue" "this" {
  name                       = "mcle-tf-queue"
  visibility_timeout_seconds = 60
  tags                       = { env = "test" }
}
