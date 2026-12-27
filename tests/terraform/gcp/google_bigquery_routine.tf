# verifies(L1): gcp/bigquery: datasets.insert, routines.insert, routines.get, routines.delete

resource "google_bigquery_dataset" "d" {
  dataset_id = "mcle_dataset"
}

resource "google_bigquery_routine" "test" {
  dataset_id      = google_bigquery_dataset.d.dataset_id
  routine_id      = "twice"
  routine_type    = "SCALAR_FUNCTION"
  language        = "SQL"
  definition_body = "x * 2"

  arguments {
    name      = "x"
    data_type = jsonencode({ typeKind = "INT64" })
  }
}
