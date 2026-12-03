# verifies(L1): gcp/iam: projects.serviceAccounts.create, projects.serviceAccounts.delete, projects.serviceAccounts.get, projects.serviceAccounts.keys.create, projects.serviceAccounts.keys.delete, projects.serviceAccounts.keys.get

resource "google_service_account" "sa" {
  account_id = "mcle-sa"
}

resource "google_service_account_key" "test" {
  service_account_id = google_service_account.sa.name
}
