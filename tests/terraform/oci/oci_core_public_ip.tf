# verifies(L1): oci/core: CreatePublicIp, DeletePublicIp, GetPublicIp

resource "oci_core_public_ip" "test" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  lifetime       = "RESERVED"
  display_name   = "mcle-ip"
}
