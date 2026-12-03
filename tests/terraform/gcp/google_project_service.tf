# verifies(L1): gcp/cloudresourcemanager: projects.get
# verifies(L1): gcp/serviceusage: services.disable, services.enable, services.list

resource "google_project_service" "test" {
  service            = "pubsub.googleapis.com"
  disable_on_destroy = true
}
