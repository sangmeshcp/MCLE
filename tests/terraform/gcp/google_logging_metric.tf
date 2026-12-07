# verifies(L1): gcp/logging: projects.metrics.create, projects.metrics.get, projects.metrics.delete

resource "google_logging_metric" "test" {
  name   = "mcle-errors"
  filter = "severity>=ERROR"

  metric_descriptor {
    metric_kind = "DELTA"
    value_type  = "INT64"
  }
}
