# verifies(L1): aws/firehose: CreateDeliveryStream, DescribeDeliveryStream, DeleteDeliveryStream

resource "aws_s3_bucket" "this" {
  bucket = "mcle-tf-firehose"
}

resource "aws_iam_role" "this" {
  name = "mcle-tf-firehose"
  assume_role_policy = jsonencode({
    Version = "2012-10-17"
    Statement = [{
      Effect    = "Allow"
      Principal = { Service = "firehose.amazonaws.com" }
      Action    = "sts:AssumeRole"
    }]
  })
}

resource "aws_kinesis_firehose_delivery_stream" "this" {
  name        = "mcle-tf-firehose"
  destination = "extended_s3"

  extended_s3_configuration {
    role_arn            = aws_iam_role.this.arn
    bucket_arn          = aws_s3_bucket.this.arn
    prefix              = "logs/!{timestamp:yyyy}/"
    error_output_prefix = "errors/!{firehose:error-output-type}/"
    buffering_size      = 1
    buffering_interval  = 60
    compression_format  = "GZIP"
  }

  tags = {
    env = "test"
  }
}
