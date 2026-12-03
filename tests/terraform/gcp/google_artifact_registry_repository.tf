# verifies(L1): gcp/artifactregistry: projects.locations.repositories.create, projects.locations.repositories.delete, projects.locations.repositories.get

resource "google_artifact_registry_repository" "test" {
  location      = "us-central1"
  repository_id = "mcle-repo"
  description   = "docker images"
  format        = "DOCKER"
  labels = {
    env = "dev"
  }
}
