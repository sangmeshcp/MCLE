# verifies(L1): gcp/cloudscheduler: projects.locations.jobs.create, projects.locations.jobs.delete, projects.locations.jobs.get, projects.locations.jobs.resume

resource "google_cloud_scheduler_job" "test" {
  name        = "mcle-job"
  region      = "us-central1"
  description = "pings example.com"
  schedule    = "*/5 * * * *"
  time_zone   = "Etc/UTC"

  http_target {
    http_method = "POST"
    uri         = "https://example.com/ping"
    body        = base64encode("{\"ping\":true}")
    headers = {
      "Content-Type" = "application/json"
    }
  }
}
