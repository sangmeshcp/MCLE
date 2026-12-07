# verifies(L1): gcp/monitoringv1: projects.dashboards.create, projects.dashboards.get, projects.dashboards.delete

resource "google_monitoring_dashboard" "test" {
  dashboard_json = jsonencode({
    displayName = "MCLE dashboard"
    gridLayout = {
      widgets = [{
        title = "CPU"
        text  = { content = "cpu", format = "MARKDOWN" }
      }]
    }
  })
}
