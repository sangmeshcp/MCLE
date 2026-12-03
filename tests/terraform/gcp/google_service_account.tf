# verifies(L1): gcp/iam: projects.serviceAccounts.create, projects.serviceAccounts.delete, projects.serviceAccounts.get

resource "google_service_account" "test" {
  account_id   = "mcle-sa"
  display_name = "MCLE service account"
  description  = "created by terraform"
}
