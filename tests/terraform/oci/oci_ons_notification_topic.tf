# verifies(L1): oci/ons: CreateTopic, DeleteTopic, GetTopic

resource "oci_ons_notification_topic" "test" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  name           = "mcle-topic"
  description    = "MCLE topic"
}
