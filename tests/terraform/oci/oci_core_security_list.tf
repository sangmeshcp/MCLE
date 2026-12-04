# verifies(L1): oci/core: CreateSecurityList, CreateVcn, DeleteSecurityList, DeleteVcn, GetSecurityList, GetVcn

resource "oci_core_vcn" "net" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  cidr_blocks    = ["10.0.0.0/16"]
  display_name   = "mcle-vcn"
  dns_label      = "mcle"
}

resource "oci_core_security_list" "test" {
  compartment_id = oci_core_vcn.net.compartment_id
  vcn_id         = oci_core_vcn.net.id
  display_name   = "mcle-sl"
  egress_security_rules {
    destination = "0.0.0.0/0"
    protocol    = "all"
  }
  ingress_security_rules {
    source   = "10.0.0.0/16"
    protocol = "6"
    tcp_options {
      min = 443
      max = 443
    }
  }
}
