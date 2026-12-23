# verifies(L1): gcp/workflows: projects.locations.workflows.create, projects.locations.workflows.get, projects.locations.workflows.delete

resource "google_workflows_workflow" "this" {
  name                = "mcle-tf-workflow"
  region              = "us-central1"
  description         = "fixture"
  deletion_protection = false
  labels              = { env = "test" }
  source_contents     = <<-YAML
    main:
      steps:
        - done:
            return: ok
  YAML
}
