# verifies(L1): oci/core: CreateVcn, DeleteVcn, GetSecurityList, GetVcn, UpdateSecurityList

resource "oci_core_vcn" "net" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  cidr_blocks    = ["10.0.0.0/16"]
  display_name   = "mcle-vcn"
  dns_label      = "mcle"
}

resource "oci_core_default_security_list" "test" {
  manage_default_resource_id = oci_core_vcn.net.default_security_list_id
  ingress_security_rules {
    source   = "0.0.0.0/0"
    protocol = "6"
    tcp_options {
      min = 22
      max = 22
    }
  }
}
