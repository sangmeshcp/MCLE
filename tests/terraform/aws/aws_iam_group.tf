# verifies(L1): aws/iam: CreateGroup, GetGroup, DeleteGroup

resource "aws_iam_group" "this" {
  name = "mcle-tf-group"
  path = "/eng/"
}
