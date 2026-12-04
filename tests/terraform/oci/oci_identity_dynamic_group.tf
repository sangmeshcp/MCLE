# verifies(L1): oci/identity: CreateDynamicGroup, DeleteDynamicGroup, GetDynamicGroup

resource "oci_identity_dynamic_group" "test" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  name           = "mcle-dg"
  description    = "MCLE test dynamic group"
  matching_rule  = "ALL {instance.compartment.id = 'ocid1.tenancy.oc1..mcle'}"
}
