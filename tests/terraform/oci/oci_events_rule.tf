# verifies(L1): oci/events: CreateRule, DeleteRule, GetRule
# verifies(L1): oci/ons: CreateTopic, DeleteTopic, GetTopic

resource "oci_ons_notification_topic" "topic" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  name           = "mcle-events"
}

resource "oci_events_rule" "test" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  display_name   = "mcle-bucket-events"
  is_enabled     = true
  condition      = jsonencode({ eventType = ["com.oraclecloud.objectstorage.createbucket"] })

  actions {
    actions {
      action_type = "ONS"
      is_enabled  = true
      topic_id    = oci_ons_notification_topic.topic.id
    }
  }
}
