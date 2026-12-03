# verifies(L1): gcp/cloudresourcemanager: projects.getIamPolicy, projects.setIamPolicy

resource "google_project_iam_binding" "test" {
  project = "mcle-project"
  role    = "roles/browser"
  members = ["user:dev@example.com", "user:ops@example.com"]
}
