# verifies(L1): gcp/pubsub: projects.topics.create, projects.topics.delete, projects.topics.get

resource "google_pubsub_topic" "test" {
  name                       = "mcle-topic"
  message_retention_duration = "86600s"
  labels = {
    env = "dev"
  }
}
