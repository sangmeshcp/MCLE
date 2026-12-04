# verifies(L1): oci/identity: CreateUser, DeleteUser, GetUser

resource "oci_identity_user" "test" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  name           = "mcle-user"
  description    = "MCLE test user"
  email          = "mcle-user@example.com"
}
