# verifies(L1): oci/logging: CreateLogGroup, DeleteLogGroup, GetLogGroup, GetWorkRequest

resource "oci_logging_log_group" "test" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  display_name   = "mcle-logs"
  description    = "MCLE log group"
}
