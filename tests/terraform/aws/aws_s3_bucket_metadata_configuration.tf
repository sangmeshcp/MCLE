# verifies(L1): aws/s3: CreateBucketMetadataConfiguration, GetBucketMetadataConfiguration, DeleteBucketMetadataConfiguration

resource "aws_s3_bucket" "b" {
  bucket = "mcle-tf-metadata"
}

resource "aws_s3_bucket_metadata_configuration" "this" {
  bucket = aws_s3_bucket.b.bucket

  metadata_configuration {
    journal_table_configuration {
      record_expiration {
        expiration = "ENABLED"
        days       = 30
      }
    }

    inventory_table_configuration {
      configuration_state = "DISABLED"
    }
  }
}
