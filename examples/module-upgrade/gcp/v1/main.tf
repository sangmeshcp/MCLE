terraform {
  required_providers {
    google = { source = "hashicorp/google" }
  }
}

resource "google_pubsub_topic" "jobs" {
  name   = "orders-jobs"
  labels = { release = "v1" }
}

resource "google_service_account" "app" {
  account_id = "orders-app"
}

resource "google_pubsub_topic" "events" {
  name = "orders-events"
}

resource "google_pubsub_topic" "legacy" {
  name = "orders-legacy"
}
