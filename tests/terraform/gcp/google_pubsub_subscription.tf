# verifies(L1): gcp/pubsub: projects.subscriptions.create, projects.subscriptions.delete, projects.subscriptions.get, projects.topics.create, projects.topics.delete, projects.topics.get

resource "google_pubsub_topic" "t" {
  name = "mcle-topic"
}

resource "google_pubsub_subscription" "test" {
  name                 = "mcle-sub"
  topic                = google_pubsub_topic.t.id
  ack_deadline_seconds = 20
  labels = {
    env = "dev"
  }
}
