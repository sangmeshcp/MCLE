# verifies(L1): aws/glue: CreateJob, GetJob, DeleteJob, CreateCrawler, GetCrawler, DeleteCrawler, GetTags

resource "aws_iam_role" "glue" {
  name = "mcle-tf-glue"
  assume_role_policy = jsonencode({
    Version   = "2012-10-17"
    Statement = [{ Effect = "Allow", Action = "sts:AssumeRole", Principal = { Service = "glue.amazonaws.com" } }]
  })
}

resource "aws_glue_job" "this" {
  name              = "mcle-tf-job"
  role_arn          = aws_iam_role.glue.arn
  glue_version      = "4.0"
  number_of_workers = 2
  worker_type       = "G.1X"

  command {
    script_location = "s3://mcle-tf/script.py"
  }

  tags = { env = "test" }
}

resource "aws_glue_crawler" "this" {
  name          = "mcle-tf-crawler"
  role          = aws_iam_role.glue.arn
  database_name = "mcle_tf_crawled"

  s3_target {
    path = "s3://mcle-tf/crawl/"
  }

  tags = { env = "test" }
}
