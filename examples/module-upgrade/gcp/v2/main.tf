terraform {
  required_providers {
    google = { source = "hashicorp/google" }
  }
}

resource "google_pubsub_topic" "jobs" {
  name   = "orders-jobs"
  labels = { release = "v2" }
}

resource "google_service_account" "app" {
  account_id = "orders-app-v2"
}

resource "google_pubsub_topic" "events" {
  name = "orders-events"
}

resource "google_pubsub_topic" "failed" {
  name = "orders-failed"
}
