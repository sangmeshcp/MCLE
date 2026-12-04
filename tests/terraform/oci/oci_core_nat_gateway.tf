# verifies(L1): oci/core: CreateNatGateway, CreateVcn, DeleteNatGateway, DeleteVcn, GetNatGateway, GetVcn

resource "oci_core_vcn" "net" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  cidr_blocks    = ["10.0.0.0/16"]
  display_name   = "mcle-vcn"
  dns_label      = "mcle"
}

resource "oci_core_nat_gateway" "test" {
  compartment_id = oci_core_vcn.net.compartment_id
  vcn_id         = oci_core_vcn.net.id
  display_name   = "mcle-nat"
}
