# verifies(L2): gcp/managedkafka: projects.locations.clusters.create, projects.locations.clusters.get, projects.locations.clusters.delete
# verifies(L2): gcp/managedkafka: projects.locations.clusters.topics.create, projects.locations.clusters.topics.get, projects.locations.clusters.topics.delete

resource "google_managed_kafka_cluster" "cluster" {
  cluster_id = "mcle-kafka"
  location   = "us-central1"
  capacity_config {
    vcpu_count   = 3
    memory_bytes = 3221225472
  }
  gcp_config {
    access_config {
      network_configs {
        subnet = "projects/mcle-project/regions/us-central1/subnetworks/default"
      }
    }
  }
}

resource "google_managed_kafka_topic" "topic" {
  topic_id           = "mcle-tf-topic"
  cluster            = google_managed_kafka_cluster.cluster.cluster_id
  location           = "us-central1"
  partition_count    = 3
  replication_factor = 3
  configs            = { "cleanup.policy" = "compact" }
}
