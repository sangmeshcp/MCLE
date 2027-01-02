# verifies(L1): gcp/clouddeploy: projects.locations.deliveryPipelines.create, projects.locations.deliveryPipelines.get, projects.locations.deliveryPipelines.delete
# verifies(L1): gcp/clouddeploy: projects.locations.targets.create, projects.locations.targets.get, projects.locations.targets.delete
resource "google_clouddeploy_target" "t" {
  name     = "mcle-target"
  location = "us-central1"
  run {
    location = "projects/mcle-project/locations/us-central1"
  }
}

resource "google_clouddeploy_delivery_pipeline" "p" {
  name     = "mcle-pipeline"
  location = "us-central1"
  serial_pipeline {
    stages {
      target_id = google_clouddeploy_target.t.name
      profiles  = []
    }
  }
}
