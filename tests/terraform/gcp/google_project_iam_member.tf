# verifies(L1): gcp/cloudresourcemanager: projects.getIamPolicy, projects.setIamPolicy

resource "google_project_iam_member" "test" {
  project = "mcle-project"
  role    = "roles/viewer"
  member  = "user:dev@example.com"
}
