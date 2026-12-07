# verifies(L1): gcp/cloudresourcemanager: projects.getIamPolicy, projects.setIamPolicy

resource "google_project_iam_audit_config" "test" {
  project = "mcle-project"
  service = "allServices"

  audit_log_config {
    log_type = "ADMIN_READ"
  }

  audit_log_config {
    log_type         = "DATA_READ"
    exempted_members = ["user:ops@example.com"]
  }
}
