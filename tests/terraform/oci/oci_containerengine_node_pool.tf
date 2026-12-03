# verifies(L1): oci/containerengine: CreateCluster, CreateNodePool, DeleteCluster, DeleteNodePool, GetCluster, GetNodePool, GetNodePoolOptions, GetWorkRequest
# verifies(L1): oci/core: CreateSubnet, CreateVcn, DeleteSubnet, DeleteVcn, GetSubnet, GetVcn
# verifies(L1): oci/identity: ListAvailabilityDomains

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

resource "oci_containerengine_node_pool" "test" {
  cluster_id         = oci_containerengine_cluster.oke.id
  compartment_id     = "ocid1.tenancy.oc1..mcle"
  name               = "mcle-pool"
  kubernetes_version = oci_containerengine_cluster.oke.kubernetes_version
  node_shape         = "VM.Standard.E4.Flex"

  node_shape_config {
    ocpus         = 2
    memory_in_gbs = 16
  }

  node_source_details {
    source_type = "IMAGE"
    image_id    = data.oci_containerengine_node_pool_option.opts.sources[0].image_id
  }

  node_config_details {
    size = 2

    placement_configs {
      availability_domain = data.oci_identity_availability_domains.ads.availability_domains[0].name
      subnet_id           = oci_core_subnet.net.id
    }
  }
}
