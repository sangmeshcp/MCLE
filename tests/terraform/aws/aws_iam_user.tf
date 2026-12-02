# verifies(L1): aws/iam: CreateUser, DeleteUser, GetUser, ListGroupsForUser

resource "aws_iam_user" "this" {
  name = "mcle-tf-user"
  tags = { team = "ci" }
}
