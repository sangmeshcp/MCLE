# verifies(L1): aws/efs: CreateFileSystem, DescribeFileSystems, DescribeLifecycleConfiguration
# verifies(L1): aws/efs: PutLifecycleConfiguration, PutFileSystemPolicy, DescribeFileSystemPolicy
# verifies(L1): aws/efs: PutBackupPolicy, DescribeBackupPolicy, DeleteFileSystem

resource "aws_efs_file_system" "this" {
  creation_token = "mcle-tf"

  lifecycle_policy {
    transition_to_ia = "AFTER_30_DAYS"
  }

  tags = { Name = "mcle-tf" }
}

resource "aws_efs_backup_policy" "this" {
  file_system_id = aws_efs_file_system.this.id

  backup_policy {
    status = "ENABLED"
  }
}

resource "aws_efs_file_system_policy" "this" {
  file_system_id = aws_efs_file_system.this.id
  policy = jsonencode({
    Version = "2012-10-17"
    Statement = [{
      Effect    = "Allow"
      Principal = { AWS = "*" }
      Action    = "elasticfilesystem:ClientMount"
      Resource  = aws_efs_file_system.this.arn
    }]
  })
}
