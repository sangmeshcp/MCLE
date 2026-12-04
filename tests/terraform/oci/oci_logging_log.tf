# verifies(L1): oci/logging: CreateLog, CreateLogGroup, DeleteLog, DeleteLogGroup, GetLog, GetLogGroup, GetWorkRequest
# verifies(L1): oci/objectstorage: CreateBucket, DeleteBucket, GetBucket, ListRetentionRules

resource "oci_logging_log_group" "group" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  display_name   = "mcle-logs"
}

resource "oci_objectstorage_bucket" "src" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  namespace      = "mcle"
  name           = "mcle-logged"
}

resource "oci_logging_log" "test" {
  display_name       = "mcle-bucket-writes"
  log_group_id       = oci_logging_log_group.group.id
  log_type           = "SERVICE"
  is_enabled         = true
  retention_duration = 30

  configuration {
    compartment_id = "ocid1.tenancy.oc1..mcle"

    source {
      category    = "write"
      resource    = oci_objectstorage_bucket.src.name
      service     = "objectstorage"
      source_type = "OCISERVICE"
    }
  }
}
