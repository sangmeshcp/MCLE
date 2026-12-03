# verifies(L1): oci/identity: CreateGroup, DeleteGroup, GetGroup

resource "oci_identity_group" "test" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  name           = "mcle-group"
  description    = "MCLE test group"
}
