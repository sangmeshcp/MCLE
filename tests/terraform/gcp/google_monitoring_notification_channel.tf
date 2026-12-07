# verifies(L1): gcp/monitoring: projects.notificationChannels.create, projects.notificationChannels.get, projects.notificationChannels.delete

resource "google_monitoring_notification_channel" "test" {
  display_name = "Ops email"
  type         = "email"

  labels = {
    email_address = "ops@example.com"
  }

  user_labels = {
    env = "dev"
  }
}
