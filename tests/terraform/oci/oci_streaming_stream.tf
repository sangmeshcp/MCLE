# verifies(L1): oci/streaming: CreateStream, CreateStreamPool, DeleteStream, DeleteStreamPool, GetStream, GetStreamPool, GetWorkRequest

resource "oci_streaming_stream_pool" "pool" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  name           = "mcle-pool"
}

resource "oci_streaming_stream" "test" {
  name               = "mcle-stream"
  partitions         = 3
  retention_in_hours = 48
  stream_pool_id     = oci_streaming_stream_pool.pool.id
}
