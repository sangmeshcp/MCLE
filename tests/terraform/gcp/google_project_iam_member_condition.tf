# verifies(L1): gcp/cloudresourcemanager: projects.getIamPolicy, projects.setIamPolicy

resource "google_project_iam_member" "test" {
  project = "mcle-project"
  role    = "roles/secretmanager.secretAccessor"
  member  = "user:dev@example.com"
  condition {
    title      = "prod only"
    expression = "resource.name.startsWith('projects/mcle-project/secrets/prod-')"
  }
}
