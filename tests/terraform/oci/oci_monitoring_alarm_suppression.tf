# verifies(L1): oci/monitoring: CreateAlarm, DeleteAlarm, GetAlarm, CreateAlarmSuppression, DeleteAlarmSuppression, GetAlarmSuppression

resource "oci_monitoring_alarm" "a" {
  compartment_id        = "ocid1.tenancy.oc1..mcle"
  metric_compartment_id = "ocid1.tenancy.oc1..mcle"
  display_name          = "mcle-alarm"
  namespace             = "mcle"
  query                 = "m[1m].mean() > 1"
  severity              = "CRITICAL"
  destinations          = ["ocid1.onstopic.oc1..t"]
  is_enabled            = true
}

resource "oci_monitoring_alarm_suppression" "test" {
  display_name        = "mcle-window"
  time_suppress_from  = "2030-01-01T00:00:00Z"
  time_suppress_until = "2030-01-02T00:00:00Z"

  alarm_suppression_target {
    target_type = "ALARM"
    alarm_id    = oci_monitoring_alarm.a.id
  }
}
