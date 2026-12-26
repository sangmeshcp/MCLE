terraform {
  required_providers {
    google  = { source = "hashicorp/google", version = "~> 8.0" }
    archive = { source = "hashicorp/archive", version = "~> 2.0" }
    random  = { source = "hashicorp/random", version = "~> 3.0" }
  }
}

provider "google" {
  project = var.project
  region  = var.region
}

variable "project" { default = "mcle-project" }
variable "region" { default = "us-central1" }
variable "name" { default = "refapp" }

# MCLE's Kafka. On Google Cloud, the bootstrap address of a Managed Kafka cluster.
variable "kafka_bootstrap" { type = string }

# The database login. The runner sets these to the external server's.
variable "db_username" { default = "refapp" }
variable "db_password" {
  default   = "change-me-locally"
  sensitive = true
}
variable "db_name" { default = "refapp" }

# --- identities ----------------------------------------------------------

resource "google_service_account" "app" {
  for_each   = toset(["service", "worker", "function"])
  account_id = "${var.name}-${each.key}"
}

locals {
  email = { for k, v in google_service_account.app : k => v.email }
  # What the service and the worker both do. Logging and monitoring have no narrower resource
  # than the project; these two roles can only write.
  telemetry = setproduct(["service", "worker"], ["roles/logging.logWriter", "roles/monitoring.metricWriter"])
}

resource "google_project_iam_member" "telemetry" {
  for_each = { for p in local.telemetry : "${p[0]}-${p[1]}" => p }
  project  = var.project
  role     = each.value[1]
  member   = "serviceAccount:${local.email[each.value[0]]}"
}

# --- configuration and secrets -------------------------------------------

resource "google_parameter_manager_parameter" "config" {
  parameter_id = "${var.name}-config"
  format       = "JSON"
}

resource "google_parameter_manager_parameter_version" "config" {
  parameter            = google_parameter_manager_parameter.config.id
  parameter_version_id = "v1"
  parameter_data       = jsonencode({ currency = "EUR" })
}

# Parameter Manager has no per-parameter policy, so the binding is on the project, limited to
# this parameter by a condition.
resource "google_project_iam_member" "config" {
  for_each = toset(["service", "worker"])
  project  = var.project
  role     = "roles/parametermanager.parameterAccessor"
  member   = "serviceAccount:${local.email[each.key]}"
  condition {
    title      = "only-${var.name}-config"
    expression = "resource.name.startsWith(\"${google_parameter_manager_parameter.config.id}\")"
  }
}

resource "random_password" "api_token" {
  length  = 32
  special = false
}

resource "google_secret_manager_secret" "app" {
  for_each  = toset(["api-token", "db"])
  secret_id = "${var.name}-${each.key}"
  replication {
    auto {}
  }
}

resource "google_secret_manager_secret_version" "api_token" {
  secret      = google_secret_manager_secret.app["api-token"].id
  secret_data = random_password.api_token.result
}

resource "google_secret_manager_secret_version" "db" {
  secret = google_secret_manager_secret.app["db"].id
  secret_data = jsonencode({
    host     = google_sql_database_instance.orders.ip_address[0].ip_address
    port     = 5432
    dbname   = var.db_name
    username = var.db_username
    password = var.db_password
  })
}

resource "google_secret_manager_secret_iam_member" "app" {
  for_each  = { service = "api-token", worker = "db" }
  secret_id = google_secret_manager_secret.app[each.value].id
  role      = "roles/secretmanager.secretAccessor"
  member    = "serviceAccount:${local.email[each.key]}"
}

# --- storage, topic and the object event ---------------------------------

resource "google_storage_bucket" "orders" {
  name                        = "${var.project}-${var.name}-orders"
  location                    = var.region
  uniform_bucket_level_access = true
  force_destroy               = true
}

resource "google_storage_bucket_iam_member" "service_writes" {
  bucket = google_storage_bucket.orders.name
  role   = "roles/storage.objectCreator"
  member = "serviceAccount:${local.email["service"]}"
}

resource "google_storage_bucket_iam_member" "worker_reads" {
  bucket = google_storage_bucket.orders.name
  role   = "roles/storage.objectViewer"
  member = "serviceAccount:${local.email["worker"]}"
}

resource "google_pubsub_topic" "orders" {
  name = "${var.name}-orders"
}

data "google_storage_project_service_account" "gcs" {}

resource "google_pubsub_topic_iam_member" "gcs_publishes" {
  topic  = google_pubsub_topic.orders.id
  role   = "roles/pubsub.publisher"
  member = "serviceAccount:${data.google_storage_project_service_account.gcs.email_address}"
}

resource "google_storage_notification" "orders" {
  bucket             = google_storage_bucket.orders.name
  topic              = google_pubsub_topic.orders.id
  payload_format     = "JSON_API_V1"
  event_types        = ["OBJECT_FINALIZE"]
  object_name_prefix = "orders/"
  depends_on         = [google_pubsub_topic_iam_member.gcs_publishes]
}

# --- KV and relational database ------------------------------------------

# The worker writes to Firestore's (default) database. `datastore.user` is the narrowest
# predefined role that writes documents.
resource "google_project_iam_member" "worker_firestore" {
  project = var.project
  role    = "roles/datastore.user"
  member  = "serviceAccount:${local.email["worker"]}"
}

resource "google_sql_database_instance" "orders" {
  name                = "${var.name}-orders"
  database_version    = "POSTGRES_16"
  region              = var.region
  deletion_protection = false
  settings {
    tier = "db-f1-micro"
  }
}

resource "google_sql_database" "orders" {
  name     = var.db_name
  instance = google_sql_database_instance.orders.name
}

resource "google_sql_user" "orders" {
  name     = var.db_username
  password = var.db_password
  instance = google_sql_database_instance.orders.name
}

# --- the function: topic to stream ---------------------------------------

data "archive_file" "function" {
  type        = "zip"
  source_dir  = "${path.module}/function"
  output_path = "${path.module}/function.zip"
}

resource "google_storage_bucket" "source" {
  name                        = "${var.project}-${var.name}-source"
  location                    = var.region
  uniform_bucket_level_access = true
  force_destroy               = true
}

resource "google_storage_bucket_object" "function" {
  name   = "function-${data.archive_file.function.output_md5}.zip"
  bucket = google_storage_bucket.source.name
  source = data.archive_file.function.output_path
}

resource "google_cloudfunctions2_function" "consume" {
  name     = "${var.name}-consume"
  location = var.region

  build_config {
    runtime     = "python312"
    entry_point = "consume"
    source {
      storage_source {
        bucket = google_storage_bucket.source.name
        object = google_storage_bucket_object.function.name
      }
    }
  }

  service_config {
    service_account_email = local.email["function"]
    environment_variables = {
      KAFKA_BOOTSTRAP = var.kafka_bootstrap
      TOPIC           = "orders"
    }
  }

  event_trigger {
    trigger_region        = var.region
    event_type            = "google.cloud.pubsub.topic.v1.messagePublished"
    pubsub_topic          = google_pubsub_topic.orders.id
    service_account_email = local.email["function"]
    retry_policy          = "RETRY_POLICY_RETRY"
  }
}

# --- what the processes are told -----------------------------------------

locals {
  # The Storage client otherwise reads bucket metadata for its tracing, which neither account
  # may do (`storage.buckets.get`): the calls fail quietly, here and on Google Cloud.
  storage_client = { DISABLE_GCS_PYTHON_CLIENT_OTEL_BUCKET_METADATA = "true" }
}

output "service" {
  value = {
    email = local.email["service"]
    env = merge(local.storage_client, {
      PROJECT      = var.project
      CONFIG       = google_parameter_manager_parameter_version.config.name
      TOKEN_SECRET = google_secret_manager_secret_version.api_token.name
      BUCKET       = google_storage_bucket.orders.name
    })
  }
}

output "worker" {
  value = {
    email = local.email["worker"]
    env = merge(local.storage_client, {
      PROJECT         = var.project
      CONFIG          = google_parameter_manager_parameter_version.config.name
      DB_SECRET       = google_secret_manager_secret_version.db.name
      KAFKA_BOOTSTRAP = var.kafka_bootstrap
      TOPIC           = "orders"
    })
  }
}

output "check" {
  value = {
    project      = var.project
    bucket       = google_storage_bucket.orders.name
    token_secret = google_secret_manager_secret_version.api_token.name
    db_secret    = google_secret_manager_secret_version.db.name
  }
}
