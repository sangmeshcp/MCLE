# verifies(L1): oci/core: CreateSubnet, CreateVcn, DeleteSubnet, DeleteVcn, GetSubnet, GetVcn
# verifies(L1): oci/functions: CreateApplication, CreateFunction, DeleteApplication, DeleteFunction, GetApplication, GetFunction, GetWorkRequest

resource "oci_core_vcn" "net" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  cidr_blocks    = ["10.0.0.0/16"]
}

resource "oci_core_subnet" "net" {
  compartment_id = oci_core_vcn.net.compartment_id
  vcn_id         = oci_core_vcn.net.id
  cidr_block     = "10.0.1.0/24"
}

resource "oci_functions_application" "app" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  display_name   = "mcle-app"
  subnet_ids     = [oci_core_subnet.net.id]
}

resource "oci_functions_function" "test" {
  application_id     = oci_functions_application.app.id
  display_name       = "mcle-fn"
  image              = "iad.ocir.io/mcle/hello:0.1"
  memory_in_mbs      = 256
  timeout_in_seconds = 60
  config             = { GREETING = "hi" }
}
