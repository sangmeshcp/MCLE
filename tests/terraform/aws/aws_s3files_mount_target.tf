# verifies(L1): aws/s3files: CreateMountTarget, GetMountTarget, DeleteMountTarget
# needs: hashicorp/aws >= 6.40.0
resource "aws_s3_bucket" "test" {
  bucket = "tf-files-mt"
}

resource "aws_iam_role" "test" {
  name = "tf-files-mt"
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

resource "aws_vpc" "test" {
  cidr_block = "10.31.0.0/16"
}

resource "aws_subnet" "test" {
  vpc_id     = aws_vpc.test.id
  cidr_block = "10.31.0.0/24"
}

resource "aws_s3files_mount_target" "test" {
  file_system_id = aws_s3files_file_system.test.id
  subnet_id      = aws_subnet.test.id
}
