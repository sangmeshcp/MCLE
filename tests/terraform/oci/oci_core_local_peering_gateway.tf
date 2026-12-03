# verifies(L1): oci/core: ConnectLocalPeeringGateways, CreateLocalPeeringGateway, CreateVcn, DeleteLocalPeeringGateway, DeleteVcn, GetLocalPeeringGateway, GetVcn

resource "oci_core_vcn" "net" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  cidr_blocks    = ["10.0.0.0/16"]
  display_name   = "mcle-vcn"
  dns_label      = "mcle"
}

resource "oci_core_vcn" "peer" {
  compartment_id = oci_core_vcn.net.compartment_id
  cidr_blocks    = ["10.1.0.0/16"]
}

resource "oci_core_local_peering_gateway" "peer" {
  compartment_id = oci_core_vcn.peer.compartment_id
  vcn_id         = oci_core_vcn.peer.id
}

resource "oci_core_local_peering_gateway" "test" {
  compartment_id = oci_core_vcn.net.compartment_id
  vcn_id         = oci_core_vcn.net.id
  display_name   = "mcle-lpg"
  peer_id        = oci_core_local_peering_gateway.peer.id
}
