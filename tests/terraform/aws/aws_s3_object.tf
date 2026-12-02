# verifies(L1): aws/s3: CopyObject, CreateBucket, DeleteBucket, DeleteObject, GetBucketAccelerateConfiguration, GetBucketAcl, GetBucketCors, GetBucketEncryption, GetBucketLifecycleConfiguration, GetBucketLogging, GetBucketPolicy, GetBucketReplication, GetBucketRequestPayment, GetBucketTagging, GetBucketVersioning, GetBucketWebsite, GetObjectLockConfiguration, GetObjectTagging, HeadBucket, HeadObject

resource "aws_s3_bucket" "b" {
  bucket = "mcle-tf-objects"
}

resource "aws_s3_object" "this" {
  bucket       = aws_s3_bucket.b.id
  key          = "config/app.json"
  content      = jsonencode({ feature = true })
  content_type = "application/json"
  tags         = { env = "test" }
}
