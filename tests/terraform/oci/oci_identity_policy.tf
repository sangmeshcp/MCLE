# verifies(L1): oci/identity: CreateGroup, CreatePolicy, DeleteGroup, DeletePolicy, GetGroup, GetPolicy

resource "oci_identity_group" "group" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  name           = "mcle-admins"
  description    = "MCLE admins"
}

resource "oci_identity_policy" "test" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  name           = "mcle-policy"
  description    = "MCLE test policy"
  statements     = ["Allow group ${oci_identity_group.group.name} to manage all-resources in tenancy"]
}
