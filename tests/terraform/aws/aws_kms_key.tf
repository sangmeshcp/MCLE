# verifies(L1): aws/kms: CreateKey, DescribeKey, GetKeyPolicy, GetKeyRotationStatus, ListResourceTags, ScheduleKeyDeletion

resource "aws_kms_key" "this" {
  description             = "mcle test key"
  deletion_window_in_days = 7
  tags                    = { env = "test" }
}
