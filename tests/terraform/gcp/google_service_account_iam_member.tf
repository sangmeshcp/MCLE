# verifies(L1): gcp/iam: projects.serviceAccounts.create, projects.serviceAccounts.delete, projects.serviceAccounts.get, projects.serviceAccounts.getIamPolicy, projects.serviceAccounts.setIamPolicy

resource "google_service_account" "sa" {
  account_id = "mcle-sa"
}

resource "google_service_account_iam_member" "test" {
  service_account_id = google_service_account.sa.name
  role               = "roles/iam.serviceAccountUser"
  member             = "user:dev@example.com"
}
