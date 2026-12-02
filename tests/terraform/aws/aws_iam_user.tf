resource "aws_iam_user" "this" {
  name = "mcle-tf-user"
  tags = { team = "ci" }
}
