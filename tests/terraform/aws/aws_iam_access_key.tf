# verifies(L1): aws/iam: CreateAccessKey, CreateUser, DeleteAccessKey, DeleteUser, GetUser, ListAccessKeys, ListGroupsForUser

resource "aws_iam_user" "u" {
  name = "mcle-tf-keyuser"
}

resource "aws_iam_access_key" "this" {
  user = aws_iam_user.u.name
}
