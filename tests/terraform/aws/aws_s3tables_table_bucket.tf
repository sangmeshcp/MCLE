# verifies(L1): aws/s3tables: CreateTableBucket, GetTableBucket, GetTableBucketMaintenanceConfiguration, DeleteTableBucket
resource "aws_s3tables_table_bucket" "test" {
  name = "tf-table-bucket"
}
