resource "aws_iam_role" "airflow" {
  name = "tf-airflow"
  assume_role_policy = jsonencode({
    Version = "2012-10-17"
    Statement = [{ Effect = "Allow", Action = "sts:AssumeRole",
    Principal = { Service = "airflow.amazonaws.com" } }]
  })
}

resource "aws_s3_bucket" "dags" {
  bucket = "tf-mwaa-dags"
}

resource "aws_mwaa_environment" "env" {
  name               = "tf-env"
  execution_role_arn = aws_iam_role.airflow.arn
  source_bucket_arn  = aws_s3_bucket.dags.arn
  dag_s3_path        = "dags"

  network_configuration {
    subnet_ids         = ["subnet-11111111", "subnet-22222222"]
    security_group_ids = ["sg-11111111"]
  }

  logging_configuration {
    task_logs {
      enabled   = true
      log_level = "INFO"
    }
  }

  tags = { env = "test" }
}
