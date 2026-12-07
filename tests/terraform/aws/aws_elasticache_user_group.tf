# verifies(L1): aws/elasticache: CreateUserGroup, DescribeUserGroups, DeleteUserGroup

resource "aws_elasticache_user" "default" {
  user_id       = "mcle-tf-default"
  user_name     = "default"
  access_string = "off ~* -@all"
  engine        = "redis"
  passwords     = ["password123456789"]
}

resource "aws_elasticache_user" "app" {
  user_id       = "mcle-tf-app"
  user_name     = "app"
  access_string = "on ~* +@all"
  engine        = "redis"
  passwords     = ["password123456789"]
}

resource "aws_elasticache_user_group" "this" {
  user_group_id = "mcle-tf-group"
  engine        = "redis"
  user_ids      = [aws_elasticache_user.default.user_id, aws_elasticache_user.app.user_id]
}
