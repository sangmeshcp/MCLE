# verifies(L1): oci/core: AddNetworkSecurityGroupSecurityRules, CreateNetworkSecurityGroup, CreateVcn, DeleteNetworkSecurityGroup, DeleteVcn, GetNetworkSecurityGroup, GetVcn, ListNetworkSecurityGroupSecurityRules, RemoveNetworkSecurityGroupSecurityRules

resource "oci_core_vcn" "net" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  cidr_blocks    = ["10.0.0.0/16"]
  display_name   = "mcle-vcn"
  dns_label      = "mcle"
}

resource "oci_core_network_security_group" "nsg" {
  compartment_id = oci_core_vcn.net.compartment_id
  vcn_id         = oci_core_vcn.net.id
}

resource "oci_core_network_security_group_security_rule" "test" {
  network_security_group_id = oci_core_network_security_group.nsg.id
  direction                 = "INGRESS"
  protocol                  = "6"
  source                    = "10.0.0.0/16"
  source_type               = "CIDR_BLOCK"
  tcp_options {
    destination_port_range {
      min = 80
      max = 80
    }
  }
}
