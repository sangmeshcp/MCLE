# verifies(L1): gcp/bigtable: projects.instances.create, projects.instances.list, projects.instances.clusters.list, projects.instances.delete

resource "google_bigtable_instance" "test" {
  name                = "mcle-bigtable"
  display_name        = "MCLE bigtable"
  deletion_protection = false

  cluster {
    cluster_id   = "mcle-bigtable-c1"
    zone         = "us-central1-a"
    num_nodes    = 1
    storage_type = "SSD"
  }

  labels = {
    env = "dev"
  }
}
