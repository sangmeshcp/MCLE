resource "aws_s3_bucket" "this" {
  bucket = "mcle-tf-bucket"
  tags   = { env = "test" }
}
