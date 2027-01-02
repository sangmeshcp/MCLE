# verifies(L1): aws/lakeformation: PutDataLakeSettings, GetDataLakeSettings
resource "aws_lakeformation_data_lake_settings" "test" {
  admins = ["arn:aws:iam::000000000000:role/lake-admin"]
}
