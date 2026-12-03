# verifies(L1): gcp/secretmanager: projects.secrets.create, projects.secrets.delete, projects.secrets.get

resource "google_secret_manager_secret" "test" {
  secret_id = "mcle-secret"
  labels = {
    env = "dev"
  }
  replication {
    auto {}
  }
}
