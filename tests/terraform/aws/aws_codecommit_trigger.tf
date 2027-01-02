# verifies(L2): aws/codecommit: PutRepositoryTriggers, GetRepositoryTriggers

resource "aws_codecommit_repository" "this" {
  repository_name = "mcle-tf-triggered"
}

resource "aws_sns_topic" "this" {
  name = "mcle-tf-pushes"
}

resource "aws_codecommit_trigger" "this" {
  repository_name = aws_codecommit_repository.this.repository_name

  trigger {
    name            = "all"
    events          = ["all"]
    destination_arn = aws_sns_topic.this.arn
  }
}
