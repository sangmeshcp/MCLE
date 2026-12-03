resource "google_bigquery_dataset" "test" {
  dataset_id    = "mcle_dataset"
  friendly_name = "MCLE"
  description   = "analytics"
  location      = "US"
  labels = {
    env = "dev"
  }
}
