# verifies(L1): gcp/compute: instanceGroupManagers.list
# verifies(L1): gcp/container: projects.locations.clusters.create, projects.locations.clusters.delete, projects.locations.clusters.get, projects.locations.clusters.nodePools.create, projects.locations.clusters.nodePools.delete, projects.locations.clusters.nodePools.get, projects.locations.clusters.nodePools.list

resource "google_container_cluster" "gke" {
  name                     = "mcle-gke"
  location                 = "us-central1-a"
  remove_default_node_pool = true
  initial_node_count       = 1
  deletion_protection      = false
}

resource "google_container_node_pool" "test" {
  name       = "mcle-pool"
  cluster    = google_container_cluster.gke.name
  location   = "us-central1-a"
  node_count = 2

  node_config {
    machine_type = "e2-small"
    labels = {
      env = "dev"
    }
  }
}
