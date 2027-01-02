# verifies(L1): aws/s3files: CreateFileSystem, GetFileSystem, DeleteFileSystem
# needs: hashicorp/aws >= 6.40.0
resource "aws_s3_bucket" "test" {
  bucket = "tf-files-fs"
}

resource "aws_iam_role" "test" {
  name = "tf-files-fs"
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
