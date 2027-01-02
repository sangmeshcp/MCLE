# verifies(L1): aws/s3files: PutSynchronizationConfiguration, GetSynchronizationConfiguration
# needs: hashicorp/aws >= 6.40.0
resource "aws_s3_bucket" "test" {
  bucket = "tf-files-sync"
}

resource "aws_iam_role" "test" {
  name = "tf-files-sync"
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

resource "aws_s3files_synchronization_configuration" "test" {
  file_system_id = aws_s3files_file_system.test.id

  import_data_rule {
    prefix         = ""
    trigger        = "ON_FILE_ACCESS"
    size_less_than = 131072
  }

  expiration_data_rule {
    days_after_last_access = 30
  }
}
