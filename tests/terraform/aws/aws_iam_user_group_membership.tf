# verifies(L1): aws/iam: AddUserToGroup, RemoveUserFromGroup, ListGroupsForUser

resource "aws_iam_group" "g" {
  name = "mcle-tf-group-members"
}

resource "aws_iam_user" "u" {
  name = "mcle-tf-member"
}

resource "aws_iam_user_group_membership" "this" {
  user   = aws_iam_user.u.name
  groups = [aws_iam_group.g.name]
}
