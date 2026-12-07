# verifies(L1): aws/elasticache: CreateUser, DescribeUsers, DeleteUser

resource "aws_elasticache_user" "this" {
  user_id       = "mcle-tf-user"
  user_name     = "app"
  access_string = "on ~app:* +@read +@write"
  engine        = "redis"
  passwords     = ["password123456789"]
}
