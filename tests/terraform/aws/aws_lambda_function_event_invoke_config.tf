# verifies(L1): aws/lambda: PutFunctionEventInvokeConfig, GetFunctionEventInvokeConfig, DeleteFunctionEventInvokeConfig

resource "aws_s3_bucket" "code" {
  bucket = "mcle-tf-lambda-eic"
}

resource "aws_s3_object" "zip" {
  bucket         = aws_s3_bucket.code.id
  key            = "fn.zip"
  content_base64 = "UEsDBBQAAAAIAAAAIVC0CHBpKwAAAC4AAAAGAAAAYXBwLnB5S0lNU8hIzEvJSS3SSC1LzSvRUUjOzytJrSjRtOJSAIKi1JLSojwFsBwXAFBLAQIUAxQAAAAIAAAAIVC0CHBpKwAAAC4AAAAGAAAAAAAAAAAAAACAAQAAAABhcHAucHlQSwUGAAAAAAEAAQA0AAAATwAAAAAA"
}

resource "aws_iam_role" "r" {
  name = "mcle-tf-lambda-eic-role"
  assume_role_policy = jsonencode({
    Version   = "2012-10-17"
    Statement = [{ Effect = "Allow", Action = "sts:AssumeRole", Principal = { Service = "lambda.amazonaws.com" } }]
  })
}

resource "aws_lambda_function" "this" {
  function_name = "mcle-tf-fn-eic"
  role          = aws_iam_role.r.arn
  runtime       = "python3.12"
  handler       = "app.handler"
  s3_bucket     = aws_s3_bucket.code.id
  s3_key        = aws_s3_object.zip.key
  memory_size   = 256
  timeout       = 10

  environment {
    variables = { STAGE = "test" }
  }

  tags = { env = "test" }
}

resource "aws_sqs_queue" "failures" {
  name = "mcle-tf-eic-failures"
}

resource "aws_lambda_function_event_invoke_config" "this" {
  function_name                = aws_lambda_function.this.function_name
  maximum_event_age_in_seconds = 600
  maximum_retry_attempts       = 1

  destination_config {
    on_failure {
      destination = aws_sqs_queue.failures.arn
    }
  }
}
