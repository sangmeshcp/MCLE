# verifies(L1): oci/database: CreateAutonomousDatabase, DeleteAutonomousDatabase, GetAutonomousDatabase
# verifies(L1): oci/workrequests: GetWorkRequest

resource "oci_database_autonomous_database" "test" {
  compartment_id           = "ocid1.tenancy.oc1..mcle"
  db_name                  = "mcleadb"
  display_name             = "mcle-adb"
  admin_password           = "MclePassw0rd#2026"
  compute_model            = "ECPU"
  compute_count            = 2
  data_storage_size_in_tbs = 1
  db_workload              = "OLTP"
  is_auto_scaling_enabled  = false
}
