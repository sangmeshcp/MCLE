# verifies(L1): aws/xray: CreateGroup, GetGroup, DeleteGroup, ListTagsForResource

resource "aws_xray_group" "this" {
  group_name        = "mcle-tf"
  filter_expression = "responsetime > 5"

  insights_configuration {
    insights_enabled      = true
    notifications_enabled = false
  }

  tags = { env = "test" }
}
