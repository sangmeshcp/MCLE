# verifies(L1): gcp/cloudbuild: projects.locations.triggers.create, projects.locations.triggers.get, projects.locations.triggers.delete
resource "google_cloudbuild_trigger" "t" {
  name     = "mcle-trigger"
  filename = "cloudbuild.yaml"
  github {
    owner = "acme"
    name  = "app"
    push {
      branch = "^main$"
    }
  }
}
