# verifies(L1): oci/identity: AddUserToGroup, CreateGroup, CreateUser, DeleteGroup, DeleteUser, GetGroup, GetUser, GetUserGroupMembership, RemoveUserFromGroup

resource "oci_identity_user" "user" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  name           = "mcle-user"
  description    = "MCLE test user"
}

resource "oci_identity_group" "group" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  name           = "mcle-group"
  description    = "MCLE test group"
}

resource "oci_identity_user_group_membership" "test" {
  user_id  = oci_identity_user.user.id
  group_id = oci_identity_group.group.id
}
