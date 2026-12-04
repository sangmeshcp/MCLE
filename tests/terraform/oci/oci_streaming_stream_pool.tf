# verifies(L1): oci/streaming: CreateStreamPool, DeleteStreamPool, GetStreamPool, GetWorkRequest

resource "oci_streaming_stream_pool" "test" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  name           = "mcle-pool"

  kafka_settings {
    auto_create_topics_enable = true
    log_retention_hours       = 48
    num_partitions            = 2
  }
}
