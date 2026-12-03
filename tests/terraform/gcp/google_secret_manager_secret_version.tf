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
