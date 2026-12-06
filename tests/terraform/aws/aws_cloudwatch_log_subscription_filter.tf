# verifies(L1): aws/logs: PutSubscriptionFilter, DescribeSubscriptionFilters, DeleteSubscriptionFilter

resource "aws_s3_bucket" "code" {
  bucket = "mcle-tf-logsub-code"
}

resource "aws_s3_object" "zip" {
  bucket         = aws_s3_bucket.code.id
  key            = "fn.zip"
  content_base64 = "UEsDBBQAAAAIAAAAIVC0CHBpKwAAAC4AAAAGAAAAYXBwLnB5S0lNU8hIzEvJSS3SSC1LzSvRUUjOzytJrSjRtOJSAIKi1JLSojwFsBwXAFBLAQIUAxQAAAAIAAAAIVC0CHBpKwAAAC4AAAAGAAAAAAAAAAAAAACAAQAAAABhcHAucHlQSwUGAAAAAAEAAQA0AAAATwAAAAAA"
}

resource "aws_iam_role" "fn" {
  name = "mcle-tf-logsub-role"
  assume_role_policy = jsonencode({
    Version   = "2012-10-17"
    Statement = [{ Effect = "Allow", Action = "sts:AssumeRole", Principal = { Service = "lambda.amazonaws.com" } }]
  })
}

resource "aws_lambda_function" "shipper" {
  function_name = "mcle-log-shipper"
  role          = aws_iam_role.fn.arn
  runtime       = "python3.12"
  handler       = "app.handler"
  s3_bucket     = aws_s3_bucket.code.id
  s3_key        = aws_s3_object.zip.key
}

resource "aws_cloudwatch_log_group" "app" {
  name = "/mcle/shipped"
}

resource "aws_lambda_permission" "logs" {
  statement_id  = "AllowCloudWatchLogs"
  action        = "lambda:InvokeFunction"
  function_name = aws_lambda_function.shipper.function_name
  principal     = "logs.amazonaws.com"
  source_arn    = "${aws_cloudwatch_log_group.app.arn}:*"
}

resource "aws_cloudwatch_log_subscription_filter" "ship" {
  name            = "ship-all"
  log_group_name  = aws_cloudwatch_log_group.app.name
  filter_pattern  = ""
  destination_arn = aws_lambda_function.shipper.arn
  distribution    = "Random"
  depends_on      = [aws_lambda_permission.logs]
}
