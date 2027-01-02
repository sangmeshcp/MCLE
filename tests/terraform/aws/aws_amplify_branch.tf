# verifies(L1): aws/amplify: CreateBranch, GetBranch, DeleteBranch
resource "aws_amplify_app" "test" {
  name = "tf-branch"
}

resource "aws_amplify_branch" "test" {
  app_id      = aws_amplify_app.test.id
  branch_name = "main"
  stage       = "PRODUCTION"
}
