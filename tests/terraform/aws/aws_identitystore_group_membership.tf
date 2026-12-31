# verifies(L1): aws/identitystore: CreateUser, DescribeUser, DeleteUser, CreateGroup, DescribeGroup, DeleteGroup, CreateGroupMembership, DescribeGroupMembership, DeleteGroupMembership

data "aws_ssoadmin_instances" "this" {}

locals {
  store = tolist(data.aws_ssoadmin_instances.this.identity_store_ids)[0]
}

resource "aws_identitystore_user" "this" {
  identity_store_id = local.store
  display_name      = "Terraform User"
  user_name         = "mcle-tf-user"

  name {
    given_name  = "Terraform"
    family_name = "User"
  }

  emails {
    value   = "tf-user@example.com"
    primary = true
  }
}

resource "aws_identitystore_group" "this" {
  identity_store_id = local.store
  display_name      = "mcle-tf-group"
  description       = "from terraform"
}

resource "aws_identitystore_group_membership" "this" {
  identity_store_id = local.store
  group_id          = aws_identitystore_group.this.group_id
  member_id         = aws_identitystore_user.this.user_id
}
