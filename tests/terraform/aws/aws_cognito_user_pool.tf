# verifies(L1): aws/cognitoidp: CreateUserPool, DescribeUserPool, DeleteUserPool, GetUserPoolMfaConfig

resource "aws_cognito_user_pool" "this" {
  name                     = "mcle-tf-pool"
  auto_verified_attributes = ["email"]
}
