# verifies(L1): gcp/compute: projects.get
# verifies(L1): gcp/storage: buckets.delete, buckets.get, buckets.insert, objects.delete, objects.get, objects.insert.media, objects.list

resource "google_storage_bucket" "b" {
  name     = "mcle-tf-bucket"
  location = "US"
}

resource "google_storage_bucket_object" "test" {
  name         = "hello.txt"
  bucket       = google_storage_bucket.b.name
  content      = "hello from mcle"
  content_type = "text/plain"
  metadata = {
    owner = "mcle"
  }
}
