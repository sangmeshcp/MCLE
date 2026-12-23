# verifies(L1): gcp/eventarc: projects.locations.triggers.create, projects.locations.triggers.get, projects.locations.triggers.delete

resource "google_storage_bucket" "src" {
  name                        = "mcle-eventarc-source"
  location                    = "US"
  uniform_bucket_level_access = true
  force_destroy               = true
}

resource "google_storage_bucket_object" "src" {
  name   = "function.zip"
  bucket = google_storage_bucket.src.name
  source = "${path.module}/function.zip"
}

resource "google_cloudfunctions2_function" "receiver" {
  name     = "mcle-receiver"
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

resource "google_service_account" "trigger" {
  account_id = "mcle-trigger"
}

resource "google_eventarc_trigger" "this" {
  name     = "mcle-trigger"
  location = "us-central1"

  matching_criteria {
    attribute = "type"
    value     = "google.cloud.pubsub.topic.v1.messagePublished"
  }

  destination {
    cloud_run_service {
      service = google_cloudfunctions2_function.receiver.name
      region  = "us-central1"
    }
  }

  service_account = google_service_account.trigger.email
}
