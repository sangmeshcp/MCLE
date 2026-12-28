# verifies(L1): oci/core: CreateSubnet, CreateVcn, DeleteSubnet, DeleteVcn, GetSubnet, GetVcn
# verifies(L1): oci/containerengine: CreateCluster, DeleteCluster, GetCluster, CreateVirtualNodePool, GetVirtualNodePool, DeleteVirtualNodePool

resource "oci_core_vcn" "net" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  cidr_blocks    = ["10.0.0.0/16"]
}

resource "oci_core_subnet" "net" {
  compartment_id = oci_core_vcn.net.compartment_id
  vcn_id         = oci_core_vcn.net.id
  cidr_block     = "10.0.1.0/24"
}

resource "oci_containerengine_cluster" "oke" {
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

data "oci_identity_availability_domains" "ads" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
}

data "oci_containerengine_node_pool_option" "opts" {
  node_pool_option_id = "all"
}

resource "oci_containerengine_virtual_node_pool" "test" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  cluster_id     = oci_containerengine_cluster.oke.id
  display_name   = "mcle-virtual"
  size           = 1

  placement_configurations {
    availability_domain = "Uocm:US-ASHBURN-AD-1"
    subnet_id           = oci_core_subnet.net.id
    fault_domain        = ["FAULT-DOMAIN-1"]
  }

  pod_configuration {
    subnet_id = oci_core_subnet.net.id
    shape     = "Pod.Standard.E4.Flex"
  }
}
