# verifies(L1): oci/core: CreateDrg, CreateRemotePeeringConnection, DeleteDrg, DeleteRemotePeeringConnection, GetDrg, GetDrgRedundancyStatus, GetRemotePeeringConnection

resource "oci_core_drg" "drg" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
}

resource "oci_core_remote_peering_connection" "test" {
  compartment_id = oci_core_drg.drg.compartment_id
  drg_id         = oci_core_drg.drg.id
  display_name   = "mcle-rpc"
}
