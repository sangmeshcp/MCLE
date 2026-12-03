resource "google_service_account" "sa" {
  account_id = "mcle-sa"
}

resource "google_service_account_iam_member" "test" {
  service_account_id = google_service_account.sa.name
  role               = "roles/iam.serviceAccountUser"
  member             = "user:dev@example.com"
}
