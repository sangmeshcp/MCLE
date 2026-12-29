# verifies(L1): oci/identity: CreateNetworkSource, DeleteNetworkSource, GetNetworkSource

resource "oci_identity_network_source" "test" {
  compartment_id     = "ocid1.tenancy.oc1..mcle"
  name               = "office"
  description        = "d"
  public_source_list = ["203.0.113.0/24"]
}
