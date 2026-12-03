# verifies(L1): gcp/compute: projects.get
# verifies(L1): gcp/storage: buckets.delete, buckets.get, buckets.getIamPolicy, buckets.insert, buckets.setIamPolicy, objects.list

resource "google_storage_bucket" "b" {
  name     = "mcle-tf-bucket"
  location = "US"
}

resource "google_storage_bucket_iam_member" "test" {
  bucket = google_storage_bucket.b.name
  role   = "roles/storage.objectViewer"
  member = "user:dev@example.com"
}
