# verifies(L1): aws/sqs: SetQueueAttributes, GetQueueAttributes

resource "aws_sqs_queue" "dlq" {
  name = "mcle-tf-redrive-dlq"
}

resource "aws_sqs_queue" "main" {
  name = "mcle-tf-redrive-main"
}

resource "aws_sqs_queue_redrive_policy" "this" {
  queue_url = aws_sqs_queue.main.id
  redrive_policy = jsonencode({
    deadLetterTargetArn = aws_sqs_queue.dlq.arn
    maxReceiveCount     = 4
  })
}

resource "aws_sqs_queue_redrive_allow_policy" "this" {
  queue_url = aws_sqs_queue.dlq.id
  redrive_allow_policy = jsonencode({
    redrivePermission = "byQueue"
    sourceQueueArns   = [aws_sqs_queue.main.arn]
  })
}
