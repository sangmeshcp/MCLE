resource "google_project_service" "test" {
  service            = "pubsub.googleapis.com"
  disable_on_destroy = true
}
