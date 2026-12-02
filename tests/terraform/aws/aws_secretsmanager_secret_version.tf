# verifies(L1): aws/secretsmanager: CreateSecret, DeleteSecret, DescribeSecret, GetResourcePolicy, GetSecretValue, PutSecretValue

resource "aws_secretsmanager_secret" "s" {
  name                    = "mcle-tf-versioned"
  recovery_window_in_days = 0
}

resource "aws_secretsmanager_secret_version" "this" {
  secret_id     = aws_secretsmanager_secret.s.id
  secret_string = jsonencode({ username = "app", password = "s3cret" })
}
