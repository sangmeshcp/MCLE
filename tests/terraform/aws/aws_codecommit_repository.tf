# verifies(L2): aws/codecommit: CreateRepository, GetRepository, DeleteRepository, ListTagsForResource

resource "aws_codecommit_repository" "this" {
  repository_name = "mcle-tf-repo"
  description     = "terraform"
  tags            = { env = "test" }
}
