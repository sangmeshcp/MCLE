resource "google_service_account" "sa" {
  account_id = "mcle-sa"
}

resource "google_service_account_key" "test" {
  service_account_id = google_service_account.sa.name
}
