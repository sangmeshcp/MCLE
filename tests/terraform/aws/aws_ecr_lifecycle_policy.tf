# verifies(L1): aws/ecr: PutLifecyclePolicy, GetLifecyclePolicy, DeleteLifecyclePolicy

resource "aws_ecr_repository" "this" {
  name         = "mcle-tf-lifecycle"
  force_delete = true
}

resource "aws_ecr_lifecycle_policy" "this" {
  repository = aws_ecr_repository.this.name
  policy = jsonencode({
    rules = [{
      rulePriority = 1
      description  = "Keep the last 10 tagged images"
      selection = {
        tagStatus     = "tagged"
        tagPrefixList = ["v"]
        countType     = "imageCountMoreThan"
        countNumber   = 10
      }
      action = { type = "expire" }
    }]
  })
}
