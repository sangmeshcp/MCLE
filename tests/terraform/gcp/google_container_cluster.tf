# verifies(L1): gcp/container: projects.locations.clusters.create, projects.locations.clusters.delete, projects.locations.clusters.get, projects.locations.clusters.nodePools.delete

resource "google_container_cluster" "test" {
  name                     = "mcle-gke"
  location                 = "us-central1-a"
  remove_default_node_pool = true
  initial_node_count       = 1
  deletion_protection      = false
  resource_labels = {
    env = "dev"
  }
}
