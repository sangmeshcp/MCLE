# verifies(L1): aws/ssoadmin: CreateAccountAssignment, DescribeAccountAssignmentCreationStatus, ListAccountAssignments, DeleteAccountAssignment, DescribeAccountAssignmentDeletionStatus
# verifies(L1): aws/identitystore: CreateGroup, DescribeGroup, DeleteGroup

data "aws_ssoadmin_instances" "this" {}

resource "aws_identitystore_group" "this" {
  identity_store_id = tolist(data.aws_ssoadmin_instances.this.identity_store_ids)[0]
  display_name      = "mcle-tf-assignees"
}

resource "aws_ssoadmin_permission_set" "this" {
  name         = "mcle-tf-assigned"
  instance_arn = tolist(data.aws_ssoadmin_instances.this.arns)[0]
}

resource "aws_ssoadmin_account_assignment" "this" {
  instance_arn       = aws_ssoadmin_permission_set.this.instance_arn
  permission_set_arn = aws_ssoadmin_permission_set.this.arn
  principal_id       = aws_identitystore_group.this.group_id
  principal_type     = "GROUP"
  target_id          = "111122223333"
  target_type        = "AWS_ACCOUNT"
}
