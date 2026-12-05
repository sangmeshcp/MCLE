# verifies(L1): aws/s3: PutBucketNotificationConfiguration, GetBucketNotificationConfiguration

resource "aws_s3_bucket" "this" {
  bucket = "mcle-tf-notify"
}

resource "aws_sqs_queue" "events" {
  name = "mcle-s3-events"
}

resource "aws_sns_topic" "events" {
  name = "mcle-s3-events"
}

resource "aws_s3_bucket_notification" "this" {
  bucket = aws_s3_bucket.this.id

  queue {
    id            = "uploads"
    queue_arn     = aws_sqs_queue.events.arn
    events        = ["s3:ObjectCreated:*"]
    filter_prefix = "uploads/"
  }

  topic {
    id            = "deletes"
    topic_arn     = aws_sns_topic.events.arn
    events        = ["s3:ObjectRemoved:*"]
    filter_suffix = ".json"
  }
}
