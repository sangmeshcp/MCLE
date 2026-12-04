# verifies(L1): oci/containerengine: CreateCluster, DeleteCluster, GetCluster, GetWorkRequest
# verifies(L1): oci/core: CreateSubnet, CreateVcn, DeleteSubnet, DeleteVcn, GetSubnet, GetVcn

resource "oci_core_vcn" "net" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  cidr_blocks    = ["10.0.0.0/16"]
}

resource "oci_core_subnet" "net" {
  compartment_id = oci_core_vcn.net.compartment_id
  vcn_id         = oci_core_vcn.net.id
  cidr_block     = "10.0.1.0/24"
}

resource "oci_containerengine_cluster" "test" {
  compartment_id     = "ocid1.tenancy.oc1..mcle"
  name               = "mcle-oke"
  vcn_id             = oci_core_vcn.net.id
  kubernetes_version = "v1.33.1"

  endpoint_config {
    subnet_id            = oci_core_subnet.net.id
    is_public_ip_enabled = true
  }

  options {
    service_lb_subnet_ids = [oci_core_subnet.net.id]
  }
}
