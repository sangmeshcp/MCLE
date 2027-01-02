# verifies(L1): aws/s3tables: CreateTable, GetTable, GetTableMaintenanceConfiguration, DeleteTable
resource "aws_s3tables_table_bucket" "test" {
  name = "tf-table-table"
}

resource "aws_s3tables_namespace" "test" {
  table_bucket_arn = aws_s3tables_table_bucket.test.arn
  namespace        = "analytics"
}

resource "aws_s3tables_table" "test" {
  table_bucket_arn = aws_s3tables_table_bucket.test.arn
  namespace        = aws_s3tables_namespace.test.namespace
  name             = "events"
  format           = "ICEBERG"
}
