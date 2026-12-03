# verifies(L1): aws/sqs: CreateQueue, DeleteQueue, GetQueueAttributes, ListQueueTags, SetQueueAttributes

resource "aws_sqs_queue" "q" {
  name = "mcle-tf-policy-queue"
}

resource "aws_sqs_queue_policy" "this" {
  queue_url = aws_sqs_queue.q.id
  policy = jsonencode({
    Version   = "2012-10-17"
    Statement = [{ Effect = "Allow", Principal = { Service = "sns.amazonaws.com" }, Action = "sqs:SendMessage", Resource = aws_sqs_queue.q.arn }]
  })
}
