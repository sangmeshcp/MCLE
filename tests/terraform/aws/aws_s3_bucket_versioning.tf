# verifies(L1): aws/s3: CreateBucket, DeleteBucket, GetBucketAccelerateConfiguration, GetBucketAcl, GetBucketCors, GetBucketEncryption, GetBucketLifecycleConfiguration, GetBucketLogging, GetBucketPolicy, GetBucketReplication, GetBucketRequestPayment, GetBucketTagging, GetBucketVersioning, GetBucketWebsite, GetObjectLockConfiguration, HeadBucket, PutBucketVersioning

resource "aws_s3_bucket" "b" {
  bucket = "mcle-tf-sub"
}

resource "aws_s3_bucket_versioning" "this" {
  bucket = aws_s3_bucket.b.id
  versioning_configuration {
    status = "Enabled"
  }
}
