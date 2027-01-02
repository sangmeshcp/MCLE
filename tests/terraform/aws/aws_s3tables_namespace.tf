# verifies(L1): aws/s3tables: CreateNamespace, GetNamespace, DeleteNamespace
resource "aws_s3tables_table_bucket" "test" {
  name = "tf-namespace-bucket"
}

resource "aws_s3tables_namespace" "test" {
  table_bucket_arn = aws_s3tables_table_bucket.test.arn
  namespace        = "analytics"
}
