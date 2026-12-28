# verifies(L1): oci/core: CreateSubnet, CreateVcn, DeleteSubnet, DeleteVcn, GetSubnet, GetVcn
# verifies(L1): oci/core: CreateInstancePool, GetInstancePool, TerminateInstancePool

resource "oci_core_vcn" "net" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  cidr_blocks    = ["10.0.0.0/16"]
}

resource "oci_core_subnet" "net" {
  compartment_id = oci_core_vcn.net.compartment_id
  vcn_id         = oci_core_vcn.net.id
  cidr_block     = "10.0.1.0/24"
}

resource "oci_core_instance_configuration" "conf" {
  compartment_id = "ocid1.tenancy.oc1..mcle"

  instance_details {
    instance_type = "compute"

    launch_details {
      compartment_id = "ocid1.tenancy.oc1..mcle"
      shape          = "VM.Standard.E4.Flex"

      shape_config {
        ocpus         = 1
        memory_in_gbs = 8
      }

      source_details {
        source_type = "image"
        image_id    = data.oci_core_images.linux.images[0].id
      }

      create_vnic_details {
        subnet_id = oci_core_subnet.net.id
      }
    }
  }
}

data "oci_identity_availability_domains" "ads" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
}

data "oci_core_images" "linux" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
}

resource "oci_core_instance_pool" "test" {
  compartment_id            = "ocid1.tenancy.oc1..mcle"
  instance_configuration_id = oci_core_instance_configuration.conf.id
  size                      = 2

  placement_configurations {
    availability_domain = data.oci_identity_availability_domains.ads.availability_domains[0].name
    primary_subnet_id   = oci_core_subnet.net.id
  }
}
