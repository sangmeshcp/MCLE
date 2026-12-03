# verifies(L1): aws/s3: CreateBucket, DeleteBucket, GetBucketAccelerateConfiguration, GetBucketAcl, GetBucketCors, GetBucketEncryption, GetBucketLifecycleConfiguration, GetBucketLogging, GetBucketPolicy, GetBucketReplication, GetBucketRequestPayment, GetBucketTagging, GetBucketVersioning, GetBucketWebsite, GetObjectLockConfiguration, HeadBucket

resource "aws_s3_bucket" "this" {
  bucket = "mcle-tf-bucket"
  tags   = { env = "test" }
}
