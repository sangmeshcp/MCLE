# verifies(L1): aws/s3: PutBucketReplication, GetBucketReplication, DeleteBucketReplication

resource "aws_iam_role" "replication" {
  name = "mcle-s3-replication"
  assume_role_policy = jsonencode({
    Version   = "2012-10-17"
    Statement = [{ Effect = "Allow", Principal = { Service = "s3.amazonaws.com" }, Action = "sts:AssumeRole" }]
  })
}

resource "aws_s3_bucket" "source" {
  bucket = "mcle-tf-repl-source"
}

resource "aws_s3_bucket" "destination" {
  bucket = "mcle-tf-repl-destination"
}

resource "aws_s3_bucket_versioning" "source" {
  bucket = aws_s3_bucket.source.id
  versioning_configuration {
    status = "Enabled"
  }
}

resource "aws_s3_bucket_versioning" "destination" {
  bucket = aws_s3_bucket.destination.id
  versioning_configuration {
    status = "Enabled"
  }
}

resource "aws_s3_bucket_replication_configuration" "this" {
  role       = aws_iam_role.replication.arn
  bucket     = aws_s3_bucket.source.id
  depends_on = [aws_s3_bucket_versioning.source, aws_s3_bucket_versioning.destination]

  rule {
    id       = "all"
    status   = "Enabled"
    priority = 1

    filter {
      prefix = ""
    }

    delete_marker_replication {
      status = "Enabled"
    }

    destination {
      bucket        = aws_s3_bucket.destination.arn
      storage_class = "STANDARD_IA"
    }
  }
}
