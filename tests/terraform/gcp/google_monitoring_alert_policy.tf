# verifies(L1): gcp/monitoring: projects.alertPolicies.create, projects.alertPolicies.delete, projects.alertPolicies.get

resource "google_monitoring_alert_policy" "test" {
  display_name = "High CPU"
  combiner     = "OR"

  conditions {
    display_name = "cpu above 80%"
    condition_threshold {
      filter          = "resource.type = \"gce_instance\" AND metric.type = \"compute.googleapis.com/instance/cpu/utilization\""
      duration        = "60s"
      comparison      = "COMPARISON_GT"
      threshold_value = 0.8
      aggregations {
        alignment_period   = "60s"
        per_series_aligner = "ALIGN_MEAN"
      }
    }
  }

  user_labels = {
    env = "dev"
  }
}
