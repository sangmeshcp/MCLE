# verifies(L1): oci/database: CreateAutonomousDatabaseBackup, DeleteAutonomousDatabaseBackup, GetAutonomousDatabaseBackup

resource "oci_database_autonomous_database" "db" {
  compartment_id           = "ocid1.tenancy.oc1..mcle"
  db_name                  = "tfadb"
  admin_password           = "Welcome#12345"
  cpu_core_count           = 1
  data_storage_size_in_tbs = 1
}

resource "oci_database_autonomous_database_backup" "test" {
  autonomous_database_id = oci_database_autonomous_database.db.id
  display_name           = "mcle-backup"
}
