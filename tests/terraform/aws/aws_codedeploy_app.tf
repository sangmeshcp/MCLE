# verifies(L2): aws/codedeploy: CreateApplication, GetApplication, DeleteApplication, ListTagsForResource

resource "aws_codedeploy_app" "this" {
  name             = "mcle-tf-app"
  compute_platform = "Server"
  tags             = { env = "test" }
}
