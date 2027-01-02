# verifies(L1): oci/filestorage: CreateFileSystem, CreateMountTarget, CreateExport, CreateSnapshot, GetFileSystem, GetMountTarget, GetExport, GetSnapshot
# verifies(L1): oci/filestorage: DeleteFileSystem, DeleteMountTarget, DeleteExport, DeleteSnapshot

resource "oci_core_vcn" "net" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  cidr_blocks    = ["10.0.0.0/16"]
}

resource "oci_core_subnet" "net" {
  compartment_id = oci_core_vcn.net.compartment_id
  vcn_id         = oci_core_vcn.net.id
  cidr_block     = "10.0.1.0/24"
}

resource "oci_file_storage_file_system" "fs" {
  availability_domain = "Uocm:US-ASHBURN-AD-1"
  compartment_id      = "ocid1.tenancy.oc1..mcle"
  display_name        = "mcle-fs"
}

resource "oci_file_storage_mount_target" "mt" {
  availability_domain = oci_file_storage_file_system.fs.availability_domain
  compartment_id      = oci_file_storage_file_system.fs.compartment_id
  subnet_id           = oci_core_subnet.net.id
  display_name        = "mcle-mt"
}

resource "oci_file_storage_export" "share" {
  export_set_id  = oci_file_storage_mount_target.mt.export_set_id
  file_system_id = oci_file_storage_file_system.fs.id
  path           = "/share"

  export_options {
    source          = "10.0.0.0/16"
    access          = "READ_WRITE"
    identity_squash = "NONE"
  }
}

resource "oci_file_storage_snapshot" "snap" {
  file_system_id = oci_file_storage_file_system.fs.id
  name           = "first"
}
