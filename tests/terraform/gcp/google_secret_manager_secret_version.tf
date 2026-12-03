# verifies(L1): gcp/secretmanager: projects.secrets.addVersion, projects.secrets.create, projects.secrets.delete, projects.secrets.get, projects.secrets.versions.access, projects.secrets.versions.destroy, projects.secrets.versions.get

resource "google_secret_manager_secret" "s" {
  secret_id = "mcle-secret"
  replication {
    auto {}
  }
}

resource "google_secret_manager_secret_version" "test" {
  secret      = google_secret_manager_secret.s.id
  secret_data = "hunter2"
}
