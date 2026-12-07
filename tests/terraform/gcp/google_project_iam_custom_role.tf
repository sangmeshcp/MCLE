# verifies(L1): gcp/iam: projects.roles.create, projects.roles.get, projects.roles.delete

resource "google_project_iam_custom_role" "test" {
  role_id     = "mcleReader"
  title       = "MCLE reader"
  description = "Reads buckets"
  permissions = ["storage.buckets.get", "storage.buckets.list"]
}
