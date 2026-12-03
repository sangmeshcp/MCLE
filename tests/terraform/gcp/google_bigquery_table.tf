# verifies(L1): gcp/bigquery: datasets.delete, datasets.get, datasets.insert, tables.delete, tables.get, tables.insert

resource "google_bigquery_dataset" "d" {
  dataset_id = "mcle_dataset"
  location   = "US"
}

resource "google_bigquery_table" "test" {
  dataset_id          = google_bigquery_dataset.d.dataset_id
  table_id            = "events"
  deletion_protection = false

  schema = jsonencode([
    { name = "id", type = "STRING", mode = "REQUIRED" },
    { name = "ts", type = "TIMESTAMP", mode = "NULLABLE" },
  ])

  labels = {
    env = "dev"
  }
}
