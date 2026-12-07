# verifies(L1): aws/iam: CreateRole, DeleteRole, GetRole, ListAttachedRolePolicies, ListInstanceProfilesForRole, ListRolePolicies
# verifies(L1): aws/lambda: AddPermission, CreateFunction, DeleteFunction, GetFunction, GetFunctionCodeSigningConfig, GetPolicy, ListVersionsByFunction, RemovePermission
# verifies(L1): aws/s3: CopyObject, CreateBucket, DeleteBucket, DeleteObject, GetBucketAccelerateConfiguration, GetBucketAcl, GetBucketCors, GetBucketEncryption, GetBucketLifecycleConfiguration, GetBucketLogging, GetBucketPolicy, GetBucketReplication, GetBucketRequestPayment, GetBucketTagging, GetBucketVersioning, GetBucketWebsite, GetObjectLockConfiguration, GetObjectTagging, HeadBucket, HeadObject

resource "aws_s3_bucket" "code" {
  bucket = "mcle-tf-perm-code"
}

resource "aws_s3_object" "zip" {
  bucket         = aws_s3_bucket.code.id
  key            = "fn.zip"
  content_base64 = "UEsDBBQAAAAIAAAAIVC0CHBpKwAAAC4AAAAGAAAAYXBwLnB5S0lNU8hIzEvJSS3SSC1LzSvRUUjOzytJrSjRtOJSAIKi1JLSojwFsBwXAFBLAQIUAxQAAAAIAAAAIVC0CHBpKwAAAC4AAAAGAAAAAAAAAAAAAACAAQAAAABhcHAucHlQSwUGAAAAAAEAAQA0AAAATwAAAAAA"
}

resource "aws_iam_role" "r" {
  name = "mcle-tf-perm-role"
  assume_role_policy = jsonencode({
    Version   = "2012-10-17"
    Statement = [{ Effect = "Allow", Action = "sts:AssumeRole", Principal = { Service = "lambda.amazonaws.com" } }]
  })
}

resource "aws_lambda_function" "fn" {
  function_name = "mcle-tf-perm-fn"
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

resource "aws_lambda_permission" "this" {
  statement_id  = "AllowSNS"
  action        = "lambda:InvokeFunction"
  function_name = aws_lambda_function.fn.function_name
  principal     = "sns.amazonaws.com"
}
