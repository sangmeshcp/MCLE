# verifies(L1): gcp/monitoring: projects.uptimeCheckConfigs.create, projects.uptimeCheckConfigs.get, projects.uptimeCheckConfigs.delete

resource "google_monitoring_uptime_check_config" "test" {
  display_name = "mcle-web"
  timeout      = "10s"
  http_check {
    path = "/"
    port = 80
  }
  monitored_resource {
    type = "uptime_url"
    labels = {
      project_id = "mcle-project"
      host       = "example.test"
    }
  }
}
