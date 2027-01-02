# verifies(L1): aws/s3files: CreateAccessPoint, GetAccessPoint, DeleteAccessPoint
# needs: hashicorp/aws >= 6.40.0
resource "aws_s3_bucket" "test" {
  bucket = "tf-files-ap"
}

resource "aws_iam_role" "test" {
  name = "tf-files-ap"
  assume_role_policy = jsonencode({
    Version = "2012-10-17"
    Statement = [{
      Effect    = "Allow"
      Action    = "sts:AssumeRole"
      Principal = { Service = "elasticfilesystem.amazonaws.com" }
    }]
  })
}

resource "aws_s3files_file_system" "test" {
  bucket   = aws_s3_bucket.test.arn
  role_arn = aws_iam_role.test.arn
}

resource "aws_s3files_access_point" "test" {
  file_system_id = aws_s3files_file_system.test.id

  posix_user {
    uid = 1000
    gid = 1000
  }
}
