# verifies(L1): aws/s3: CreateBucket, DeleteBucket, DeletePublicAccessBlock, GetBucketAccelerateConfiguration, GetBucketAcl, GetBucketCors, GetBucketEncryption, GetBucketLifecycleConfiguration, GetBucketLogging, GetBucketPolicy, GetBucketReplication, GetBucketRequestPayment, GetBucketTagging, GetBucketVersioning, GetBucketWebsite, GetObjectLockConfiguration, GetPublicAccessBlock, HeadBucket, PutPublicAccessBlock

resource "aws_s3_bucket" "b" {
  bucket = "mcle-tf-sub"
}

resource "aws_s3_bucket_public_access_block" "this" {
  bucket                  = aws_s3_bucket.b.id
  block_public_acls       = true
  block_public_policy     = true
  ignore_public_acls      = true
  restrict_public_buckets = true
}
