# verifies(L1): oci/core: CreateDrg, DeleteDrg, GetDrg, GetDrgRedundancyStatus

resource "oci_core_drg" "test" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  display_name   = "mcle-drg"
}
