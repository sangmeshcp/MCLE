# verifies(L2): aws/codebuild: ImportSourceCredentials, ListSourceCredentials, DeleteSourceCredentials

resource "aws_codebuild_source_credential" "this" {
  auth_type   = "PERSONAL_ACCESS_TOKEN"
  server_type = "GITHUB"
  token       = "example"
}
