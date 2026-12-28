# verifies(L1): oci/logging: CreateLogSavedSearch, DeleteLogSavedSearch, GetLogSavedSearch

resource "oci_logging_log_saved_search" "test" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  name           = "mcle-search"
  query          = "search \"x\""
}
