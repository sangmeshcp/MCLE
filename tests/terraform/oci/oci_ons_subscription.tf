# verifies(L1): oci/ons: CreateSubscription, CreateTopic, DeleteSubscription, DeleteTopic, GetSubscription, GetTopic

resource "oci_ons_notification_topic" "topic" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  name           = "mcle-alerts"
}

resource "oci_ons_subscription" "test" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  topic_id       = oci_ons_notification_topic.topic.id
  protocol       = "HTTPS"
  endpoint       = "https://example.com/hook"
}
