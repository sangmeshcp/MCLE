# verifies(L1): gcp/spanner: projects.instances.create, projects.instances.get, projects.instances.delete

resource "google_spanner_instance" "test" {
  name             = "mcle-spanner"
  config           = "regional-us-central1"
  display_name     = "MCLE spanner"
  processing_units = 100

  labels = {
    env = "dev"
  }
}
