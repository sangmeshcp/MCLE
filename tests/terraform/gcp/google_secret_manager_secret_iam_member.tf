resource "google_secret_manager_secret" "s" {
  secret_id = "mcle-secret"
  replication {
    auto {}
  }
}

resource "google_secret_manager_secret_iam_member" "test" {
  secret_id = google_secret_manager_secret.s.id
  role      = "roles/secretmanager.secretAccessor"
  member    = "user:dev@example.com"
}
