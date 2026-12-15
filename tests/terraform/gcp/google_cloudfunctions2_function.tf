# verifies(L1): gcp/cloudfunctions: projects.locations.functions.create, projects.locations.functions.delete, projects.locations.functions.get
# verifies(L1): gcp/compute: projects.get
# verifies(L1): gcp/storage: buckets.delete, buckets.get, buckets.insert, objects.delete, objects.get, objects.insert.media, objects.list

resource "google_storage_bucket" "src" {
  name                        = "mcle-fn-source"
  location                    = "US"
  uniform_bucket_level_access = true
  force_destroy               = true
}

resource "google_storage_bucket_object" "src" {
  name   = "function.zip"
  bucket = google_storage_bucket.src.name
  source = "${path.module}/function.zip"
}

resource "google_cloudfunctions2_function" "test" {
  name     = "mcle-fn"
  location = "us-central1"

  build_config {
    runtime     = "python312"
    entry_point = "main"
    source {
      storage_source {
        bucket = google_storage_bucket.src.name
        object = google_storage_bucket_object.src.name
      }
    }
  }

  service_config {
    max_instance_count = 1
    available_memory   = "256M"
    timeout_seconds    = 60
  }
}
