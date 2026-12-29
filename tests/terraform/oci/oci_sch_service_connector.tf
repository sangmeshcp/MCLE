# verifies(L2): oci/connectorhub: CreateServiceConnector, GetServiceConnector, DeleteServiceConnector, GetWorkRequest
resource "oci_streaming_stream" "from" {
  compartment_id = "ocid1.compartment.oc1..mcle"
  name           = "from"
  partitions     = 1
}

resource "oci_streaming_stream" "to" {
  compartment_id = "ocid1.compartment.oc1..mcle"
  name           = "to"
  partitions     = 1
}

resource "oci_sch_service_connector" "test" {
  compartment_id = "ocid1.compartment.oc1..mcle"
  display_name   = "mcle-connector"
  source {
    kind      = "streaming"
    stream_id = oci_streaming_stream.from.id
    cursor {
      kind = "TRIM_HORIZON"
    }
  }
  target {
    kind      = "streaming"
    stream_id = oci_streaming_stream.to.id
  }
}
