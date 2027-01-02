# verifies(L1): aws/kms: CreateKey, ReplicateKey, DescribeKey, ScheduleKeyDeletion
provider "aws" {
  alias  = "west"
  region = "eu-west-1"
}

resource "aws_kms_key" "primary" {
  multi_region            = true
  deletion_window_in_days = 7
}

resource "aws_kms_replica_key" "test" {
  provider                = aws.west
  primary_key_arn         = aws_kms_key.primary.arn
  deletion_window_in_days = 7
}
