resource "google_artifact_registry_repository" "test" {
  location      = "us-central1"
  repository_id = "mcle-repo"
  description   = "docker images"
  format        = "DOCKER"
  labels = {
    env = "dev"
  }
}
