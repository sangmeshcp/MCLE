# verifies(L1): gcp/cloudtasks: projects.locations.queues.create, projects.locations.queues.delete, projects.locations.queues.get

resource "google_cloud_tasks_queue" "test" {
  name     = "mcle-queue"
  location = "us-central1"

  rate_limits {
    max_concurrent_dispatches = 3
    max_dispatches_per_second = 2
  }

  retry_config {
    max_attempts       = 5
    max_retry_duration = "4s"
    max_backoff        = "3s"
    min_backoff        = "2s"
    max_doublings      = 1
  }
}
