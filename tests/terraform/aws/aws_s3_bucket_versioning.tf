resource "aws_s3_bucket" "b" {
  bucket = "mcle-tf-sub"
}

resource "aws_s3_bucket_versioning" "this" {
  bucket = aws_s3_bucket.b.id
  versioning_configuration {
    status = "Enabled"
  }
}
