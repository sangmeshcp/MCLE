# verifies(L1): aws/secretsmanager: PutResourcePolicy, GetResourcePolicy, DeleteResourcePolicy

resource "aws_secretsmanager_secret" "this" {
  name                    = "mcle-tf-secret-policy"
  recovery_window_in_days = 0
}

resource "aws_secretsmanager_secret_policy" "this" {
  secret_arn = aws_secretsmanager_secret.this.arn
  policy = jsonencode({
    Version = "2012-10-17"
    Statement = [{
      Sid       = "AllowRead"
      Effect    = "Allow"
      Principal = { AWS = "arn:aws:iam::000000000000:root" }
      Action    = "secretsmanager:GetSecretValue"
      Resource  = "*"
    }]
  })
}
