# verifies(L1): ibm/iamaccessgroups: add_members_to_access_group, create_access_group, delete_access_group, get_access_group, list_access_group_members, remove_member_from_access_group
# verifies(L1): ibm/iamidentity: create_service_id, delete_service_id, get_service_id, get_token, list_profiles, list_service_ids
# verifies(L1): ibm/usermanagement: list_users

resource "ibm_iam_access_group" "test" {
  name = "mcle-group"
}

resource "ibm_iam_service_id" "test" {
  name = "mcle-service-id"
}

resource "ibm_iam_access_group_members" "test" {
  access_group_id = ibm_iam_access_group.test.id
  iam_service_ids = [ibm_iam_service_id.test.id]
}
