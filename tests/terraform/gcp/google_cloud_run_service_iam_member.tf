# verifies(L1): gcp/run: projects.locations.services.create, projects.locations.services.delete, projects.locations.services.get
# verifies(L1): gcp/runv1: projects.locations.services.getIamPolicy, projects.locations.services.setIamPolicy

resource "google_cloud_run_v2_service" "svc" {
  name                = "mcle-api"
  location            = "us-central1"
  deletion_protection = false

  template {
    containers {
      image = "us-docker.pkg.dev/cloudrun/container/hello"
    }
  }
}

resource "google_cloud_run_service_iam_member" "test" {
  service  = google_cloud_run_v2_service.svc.name
  location = google_cloud_run_v2_service.svc.location
  role     = "roles/run.invoker"
  member   = "allUsers"
}
