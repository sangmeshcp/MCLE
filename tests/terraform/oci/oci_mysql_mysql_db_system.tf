# verifies(L1): oci/core: CreateSubnet, CreateVcn, DeleteSubnet, DeleteVcn, GetSubnet, GetVcn
# verifies(L1): oci/identity: ListAvailabilityDomains
# verifies(L1): oci/mysql: CreateDbSystem, DeleteDbSystem, GetDbSystem

resource "oci_core_vcn" "net" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  cidr_blocks    = ["10.0.0.0/16"]
}

resource "oci_core_subnet" "net" {
  compartment_id = oci_core_vcn.net.compartment_id
  vcn_id         = oci_core_vcn.net.id
  cidr_block     = "10.0.1.0/24"
}

data "oci_identity_availability_domains" "ads" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
}

resource "oci_mysql_mysql_db_system" "test" {
  compartment_id          = "ocid1.tenancy.oc1..mcle"
  availability_domain     = data.oci_identity_availability_domains.ads.availability_domains[0].name
  subnet_id               = oci_core_subnet.net.id
  shape_name              = "MySQL.2"
  admin_username          = "admin"
  admin_password          = "MclePassw0rd#2026"
  display_name            = "mcle-mysql"
  data_storage_size_in_gb = 50
  hostname_label          = "mcledb"
}
