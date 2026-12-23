# verifies(L1): aws/cognitoidp: CreateGroup, GetGroup, DeleteGroup

resource "aws_cognito_user_pool" "this" {
  name = "mcle-tf-group-pool"
}

resource "aws_cognito_user_group" "this" {
  user_pool_id = aws_cognito_user_pool.this.id
  name         = "admins"
  precedence   = 1
}
