# verifies(L1): oci/identity: CreateCompartment, DeleteCompartment, GetCompartment

resource "oci_identity_compartment" "test" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  name           = "mcle-compartment"
  description    = "MCLE test compartment"
  enable_delete  = true
  freeform_tags = {
    env = "dev"
  }
}
