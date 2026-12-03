# verifies(L1): gcp/compute: projects.get
# verifies(L1): gcp/storage: buckets.delete, buckets.get, buckets.insert, objects.list

resource "google_storage_bucket" "test" {
  name                        = "mcle-tf-bucket"
  location                    = "US"
  uniform_bucket_level_access = true
  force_destroy               = true

  versioning {
    enabled = true
  }

  lifecycle_rule {
    condition {
      age = 30
    }
    action {
      type = "Delete"
    }
  }

  labels = {
    env = "dev"
  }
}
