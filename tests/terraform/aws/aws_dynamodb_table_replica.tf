# verifies(L1): aws/dynamodb: CreateTable, DescribeTable, UpdateTable, DeleteTable
# A global table, its replica declared with a `replica` block.

resource "aws_dynamodb_table" "this" {
  name             = "mcle-tf-global"
  billing_mode     = "PAY_PER_REQUEST"
  hash_key         = "id"
  stream_enabled   = true
  stream_view_type = "NEW_AND_OLD_IMAGES"

  attribute {
    name = "id"
    type = "S"
  }

  replica {
    region_name = "us-west-2"
  }
}
