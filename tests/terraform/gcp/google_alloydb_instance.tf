# verifies(L2): gcp/alloydb: projects.locations.clusters.create, projects.locations.clusters.get, projects.locations.clusters.delete
# verifies(L2): gcp/alloydb: projects.locations.clusters.instances.create, projects.locations.clusters.instances.get, projects.locations.clusters.users.create

resource "google_alloydb_cluster" "cluster" {
  cluster_id = "mcle-tf"
  location   = "us-central1"
  network_config {
    network = "projects/mcle-project/global/networks/default"
  }
  initial_user {
    password = "s3cret-password"
  }
  deletion_protection = false
}

resource "google_alloydb_instance" "primary" {
  cluster       = google_alloydb_cluster.cluster.name
  instance_id   = "primary"
  instance_type = "PRIMARY"
  machine_config {
    cpu_count = 2
  }
}

resource "google_alloydb_user" "app" {
  cluster   = google_alloydb_cluster.cluster.name
  user_id   = "app"
  user_type = "ALLOYDB_BUILT_IN"
  password  = "app-password"

  depends_on = [google_alloydb_instance.primary]
}
