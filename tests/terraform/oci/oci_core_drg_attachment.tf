# verifies(L1): oci/core: CreateDrg, CreateDrgAttachment, CreateVcn, DeleteDrg, DeleteDrgAttachment, DeleteVcn, GetDrg, GetDrgAttachment, GetDrgRedundancyStatus, GetVcn

resource "oci_core_vcn" "net" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  cidr_blocks    = ["10.0.0.0/16"]
  display_name   = "mcle-vcn"
  dns_label      = "mcle"
}

resource "oci_core_drg" "drg" {
  compartment_id = oci_core_vcn.net.compartment_id
}

resource "oci_core_drg_attachment" "test" {
  drg_id = oci_core_drg.drg.id
  network_details {
    id   = oci_core_vcn.net.id
    type = "VCN"
  }
}
