# verifies(L1): oci/core: AttachVolume, CreateSubnet, CreateVcn, CreateVolume, DeleteSubnet, DeleteVcn, DeleteVolume, DetachVolume, GetBootVolume, GetInstance, GetSubnet, GetVcn, GetVnic, GetVolume, GetVolumeAttachment, GetVolumeBackupPolicyAssetAssignment, LaunchInstance, ListBootVolumeAttachments, ListImages, ListIpv6s, ListVnicAttachments, TerminateInstance
# verifies(L1): oci/identity: ListAvailabilityDomains

resource "oci_core_vcn" "net" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  cidr_blocks    = ["10.0.0.0/16"]
  display_name   = "mcle-vcn"
  dns_label      = "mcle"
}

resource "oci_core_subnet" "net" {
  compartment_id = oci_core_vcn.net.compartment_id
  vcn_id         = oci_core_vcn.net.id
  cidr_block     = "10.0.1.0/24"
  dns_label      = "app"
}

data "oci_identity_availability_domains" "ads" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
}

data "oci_core_images" "ol" {
  compartment_id           = "ocid1.tenancy.oc1..mcle"
  operating_system         = "Oracle Linux"
  operating_system_version = "9"
  shape                    = "VM.Standard.E4.Flex"
}

resource "oci_core_instance" "vm" {
  compartment_id      = "ocid1.tenancy.oc1..mcle"
  availability_domain = data.oci_identity_availability_domains.ads.availability_domains[0].name
  shape               = "VM.Standard.E4.Flex"
  display_name        = "mcle-vm"

  shape_config {
    ocpus         = 1
    memory_in_gbs = 16
  }

  create_vnic_details {
    subnet_id        = oci_core_subnet.net.id
    assign_public_ip = true
    hostname_label   = "vm"
  }

  source_details {
    source_type = "image"
    source_id   = data.oci_core_images.ol.images[0].id
  }

  metadata = {
    ssh_authorized_keys = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIMcle mcle"
  }
}

resource "oci_core_volume" "data" {
  compartment_id      = "ocid1.tenancy.oc1..mcle"
  availability_domain = data.oci_identity_availability_domains.ads.availability_domains[0].name
  display_name        = "mcle-data"
  size_in_gbs         = 100
}

resource "oci_core_volume_attachment" "test" {
  attachment_type = "paravirtualized"
  instance_id     = oci_core_instance.vm.id
  volume_id       = oci_core_volume.data.id
  display_name    = "mcle-attach"
}
