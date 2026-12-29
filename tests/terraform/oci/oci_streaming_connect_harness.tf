# verifies(L1): oci/streaming: CreateConnectHarness, DeleteConnectHarness, GetConnectHarness

resource "oci_streaming_connect_harness" "test" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  name           = "mcle-harness"
}
