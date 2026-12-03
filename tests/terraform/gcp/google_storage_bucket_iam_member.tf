resource "google_storage_bucket" "b" {
  name     = "mcle-tf-bucket"
  location = "US"
}

resource "google_storage_bucket_iam_member" "test" {
  bucket = google_storage_bucket.b.name
  role   = "roles/storage.objectViewer"
  member = "user:dev@example.com"
}
