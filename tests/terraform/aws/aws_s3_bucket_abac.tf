# verifies(L1): aws/s3: PutBucketAbac, GetBucketAbac

resource "aws_s3_bucket" "b" {
  bucket = "mcle-tf-abac"
}

resource "aws_s3_bucket_abac" "this" {
  bucket = aws_s3_bucket.b.bucket

  abac_status {
    status = "Enabled"
  }
}
