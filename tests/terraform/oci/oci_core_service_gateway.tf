# verifies(L1): oci/core: CreateServiceGateway, CreateVcn, DeleteServiceGateway, DeleteVcn, GetServiceGateway, GetVcn, ListServices

resource "oci_core_vcn" "net" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  cidr_blocks    = ["10.0.0.0/16"]
  display_name   = "mcle-vcn"
  dns_label      = "mcle"
}

data "oci_core_services" "all" {
  filter {
    name   = "name"
    values = ["All .* Services In Oracle Services Network"]
    regex  = true
  }
}

resource "oci_core_service_gateway" "test" {
  compartment_id = oci_core_vcn.net.compartment_id
  vcn_id         = oci_core_vcn.net.id
  services {
    service_id = data.oci_core_services.all.services[0].id
  }
}
