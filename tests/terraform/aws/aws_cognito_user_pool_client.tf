# verifies(L1): aws/cognitoidp: CreateUserPoolClient, DescribeUserPoolClient, DeleteUserPoolClient

resource "aws_cognito_user_pool" "this" {
  name = "mcle-tf-client-pool"
}

resource "aws_cognito_user_pool_client" "this" {
  user_pool_id        = aws_cognito_user_pool.this.id
  name                = "web"
  explicit_auth_flows = ["ALLOW_USER_SRP_AUTH", "ALLOW_REFRESH_TOKEN_AUTH"]
}
