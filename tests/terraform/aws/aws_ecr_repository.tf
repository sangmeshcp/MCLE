# verifies(L1): aws/ecr: CreateRepository, DeleteRepository, DescribeRepositories, ListTagsForResource

resource "aws_ecr_repository" "this" {
  name                 = "mcle-tf-repo"
  image_tag_mutability = "IMMUTABLE"
  image_scanning_configuration {
    scan_on_push = true
  }
  tags = { env = "test" }
}
