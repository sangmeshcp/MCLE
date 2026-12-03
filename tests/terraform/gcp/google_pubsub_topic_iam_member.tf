# verifies(L1): gcp/pubsub: projects.topics.create, projects.topics.delete, projects.topics.get, projects.topics.getIamPolicy, projects.topics.setIamPolicy

resource "google_pubsub_topic" "t" {
  name = "mcle-topic"
}

resource "google_pubsub_topic_iam_member" "test" {
  topic  = google_pubsub_topic.t.name
  role   = "roles/pubsub.publisher"
  member = "user:dev@example.com"
}
