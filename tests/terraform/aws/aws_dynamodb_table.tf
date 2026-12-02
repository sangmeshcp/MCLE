# verifies(L1): aws/dynamodb: CreateTable, DeleteTable, DescribeContinuousBackups, DescribeTable, DescribeTimeToLive, ListTagsOfResource

resource "aws_dynamodb_table" "this" {
  name         = "mcle-tf-table"
  billing_mode = "PAY_PER_REQUEST"
  hash_key     = "pk"

  attribute {
    name = "pk"
    type = "S"
  }

  tags = { env = "test" }
}
