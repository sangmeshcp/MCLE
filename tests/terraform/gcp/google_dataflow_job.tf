# verifies(L1): gcp/dataflow: projects.locations.templates.create, projects.locations.jobs.get, projects.locations.jobs.update

resource "google_dataflow_job" "words" {
  name              = "mcle-tf-words"
  region            = "us-central1"
  template_gcs_path = "gs://dataflow-templates/latest/Word_Count"
  temp_gcs_location = "gs://mcle-tf-bucket/tmp"
  parameters = {
    inputFile = "gs://dataflow-samples/shakespeare/kinglear.txt"
  }
  on_delete = "cancel"
}
