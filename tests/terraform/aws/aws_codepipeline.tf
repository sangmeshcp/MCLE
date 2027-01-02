# verifies(L2): aws/codepipeline: CreatePipeline, GetPipeline, DeletePipeline, ListTagsForResource

resource "aws_s3_bucket" "this" {
  bucket = "mcle-tf-artifacts"
}

resource "aws_iam_role" "this" {
  name = "mcle-tf-pipeline"
  assume_role_policy = jsonencode({
    Version   = "2012-10-17"
    Statement = [{ Effect = "Allow", Principal = { Service = "codepipeline.amazonaws.com" }, Action = "sts:AssumeRole" }]
  })
}

resource "aws_codepipeline" "this" {
  name     = "mcle-tf-pipeline"
  role_arn = aws_iam_role.this.arn

  artifact_store {
    location = aws_s3_bucket.this.bucket
    type     = "S3"
  }

  stage {
    name = "Source"
    action {
      name             = "Source"
      category         = "Source"
      owner            = "AWS"
      provider         = "S3"
      version          = "1"
      output_artifacts = ["source"]
      configuration = {
        S3Bucket    = "mcle-tf-artifacts"
        S3ObjectKey = "app.zip"
      }
    }
  }

  stage {
    name = "Deploy"
    action {
      name            = "Deploy"
      category        = "Deploy"
      owner           = "AWS"
      provider        = "S3"
      version         = "1"
      input_artifacts = ["source"]
      configuration = {
        BucketName = "mcle-tf-artifacts"
        Extract    = "true"
      }
    }
  }

  tags = { env = "test" }
}
