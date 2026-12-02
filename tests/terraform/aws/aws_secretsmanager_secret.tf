# verifies(L1): aws/secretsmanager: CreateSecret, DeleteSecret, DescribeSecret, GetResourcePolicy

resource "aws_secretsmanager_secret" "this" {
  name                    = "mcle-tf-secret"
  recovery_window_in_days = 0
}
