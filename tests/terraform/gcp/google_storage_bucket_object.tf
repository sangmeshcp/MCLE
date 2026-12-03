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
