# verifies(L1): aws/lakeformation: GrantPermissions, ListPermissions, RevokePermissions
# The provider is configured not to look up the account, so name the catalog.
resource "aws_glue_catalog_database" "test" {
  catalog_id = "000000000000"
  name       = "tf_lake"
}

resource "aws_lakeformation_permissions" "test" {
  principal   = "arn:aws:iam::000000000000:role/analyst"
  permissions = ["CREATE_TABLE", "DESCRIBE"]

  database {
    name = aws_glue_catalog_database.test.name
  }
}
