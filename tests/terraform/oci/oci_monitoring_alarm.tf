# verifies(L1): oci/monitoring: CreateAlarm, DeleteAlarm, GetAlarm
# verifies(L1): oci/ons: CreateTopic, DeleteTopic, GetTopic

resource "oci_ons_notification_topic" "topic" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  name           = "mcle-alarms"
}

resource "oci_monitoring_alarm" "test" {
  compartment_id        = "ocid1.tenancy.oc1..mcle"
  display_name          = "mcle-cpu"
  is_enabled            = true
  metric_compartment_id = "ocid1.tenancy.oc1..mcle"
  namespace             = "oci_computeagent"
  query                 = "CpuUtilization[1m].mean() > 80"
  severity              = "CRITICAL"
  destinations          = [oci_ons_notification_topic.topic.id]
  body                  = "CPU is high"
}
