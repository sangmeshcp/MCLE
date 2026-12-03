resource "google_logging_project_sink" "test" {
  name                   = "mcle-sink"
  destination            = "storage.googleapis.com/mcle-logs"
  filter                 = "severity >= ERROR"
  unique_writer_identity = true
}
