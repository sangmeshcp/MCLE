# verifies(L1): oci/core: CreateInternetGateway, CreateVcn, DeleteInternetGateway, DeleteVcn, GetInternetGateway, GetRouteTable, GetVcn, UpdateRouteTable

resource "oci_core_vcn" "net" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  cidr_blocks    = ["10.0.0.0/16"]
}

resource "oci_core_internet_gateway" "ig" {
  compartment_id = oci_core_vcn.net.compartment_id
  vcn_id         = oci_core_vcn.net.id
}

resource "oci_core_default_route_table" "test" {
  manage_default_resource_id = oci_core_vcn.net.default_route_table_id
  route_rules {
    destination       = "0.0.0.0/0"
    destination_type  = "CIDR_BLOCK"
    network_entity_id = oci_core_internet_gateway.ig.id
  }
}
