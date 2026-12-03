# verifies(L1): gcp/run: projects.locations.services.create, projects.locations.services.delete, projects.locations.services.get

resource "google_cloud_run_v2_service" "test" {
  name                = "mcle-api"
  location            = "us-central1"
  deletion_protection = false
  ingress             = "INGRESS_TRAFFIC_ALL"

  template {
    containers {
      image = "us-docker.pkg.dev/cloudrun/container/hello"
    }
  }
}
