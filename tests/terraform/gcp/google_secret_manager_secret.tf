# verifies(L1): gcp/secretmanager: projects.secrets.create, projects.secrets.get, projects.secrets.delete

resource "google_secret_manager_secret" "test" {
  secret_id = "mcle-secret"
  labels = {
    env = "dev"
  }
  replication {
    auto {}
  }
}
