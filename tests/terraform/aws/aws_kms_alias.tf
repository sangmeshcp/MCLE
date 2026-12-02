# verifies(L1): aws/kms: CreateAlias, CreateKey, DeleteAlias, DescribeKey, GetKeyPolicy, GetKeyRotationStatus, ListAliases, ListResourceTags, ScheduleKeyDeletion

resource "aws_kms_key" "k" {
  description = "aliased"
}

resource "aws_kms_alias" "this" {
  name          = "alias/mcle-tf"
  target_key_id = aws_kms_key.k.key_id
}
