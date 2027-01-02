# verifies(L1): aws/backup: CreateBackupVault, DescribeBackupVault, DeleteBackupVault, ListTags
# verifies(L1): aws/backup: PutBackupVaultAccessPolicy, GetBackupVaultAccessPolicy
# verifies(L1): aws/backup: CreateBackupPlan, GetBackupPlan, DeleteBackupPlan
# verifies(L1): aws/backup: CreateBackupSelection, GetBackupSelection, DeleteBackupSelection

resource "aws_backup_vault" "this" {
  name = "mcle-tf"
  tags = { env = "test" }
}

resource "aws_backup_vault_policy" "this" {
  backup_vault_name = aws_backup_vault.this.name
  policy = jsonencode({
    Version = "2012-10-17"
    Statement = [{
      Effect    = "Deny"
      Principal = { AWS = "*" }
      Action    = "backup:DeleteRecoveryPoint"
      Resource  = "*"
    }]
  })
}

resource "aws_backup_plan" "this" {
  name = "mcle-tf"

  rule {
    rule_name         = "daily"
    target_vault_name = aws_backup_vault.this.name
    schedule          = "cron(0 5 * * ? *)"

    lifecycle {
      delete_after = 14
    }
  }
}

resource "aws_iam_role" "this" {
  name = "mcle-tf-backup"
  assume_role_policy = jsonencode({
    Version = "2012-10-17"
    Statement = [{
      Effect    = "Allow"
      Principal = { Service = "backup.amazonaws.com" }
      Action    = "sts:AssumeRole"
    }]
  })
}

resource "aws_backup_selection" "this" {
  name         = "mcle-tf"
  plan_id      = aws_backup_plan.this.id
  iam_role_arn = aws_iam_role.this.arn
  resources    = ["arn:aws:dynamodb:*:*:table/*"]
}
