resource "aws_secretsmanager_secret" "orders" {
  name                    = "orders"
  recovery_window_in_days = 0
}

resource "aws_secretsmanager_secret_version" "orders" {
  secret_id     = aws_secretsmanager_secret.orders.id
  secret_string = "s3cret"
}
