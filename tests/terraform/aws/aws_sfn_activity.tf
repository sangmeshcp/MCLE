# verifies(L1): aws/sfn: CreateActivity, DescribeActivity, DeleteActivity, ListTagsForResource

resource "aws_sfn_activity" "this" {
  name = "mcle-tf-activity"
  tags = { env = "test" }
}
