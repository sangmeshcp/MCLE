# verifies(L1): aws/s3: PutBucketMetricsConfiguration, GetBucketMetricsConfiguration, DeleteBucketMetricsConfiguration

resource "aws_s3_bucket" "this" {
  bucket = "mcle-tf-metric"
}

resource "aws_s3_bucket_metric" "all" {
  bucket = aws_s3_bucket.this.id
  name   = "EntireBucket"
}

resource "aws_s3_bucket_metric" "filtered" {
  bucket = aws_s3_bucket.this.id
  name   = "ImportantDocs"

  filter {
    prefix = "documents/"
    tags = {
      priority = "high"
    }
  }
}
