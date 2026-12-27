terraform {
  required_providers {
    ibm    = { source = "IBM-Cloud/ibm", version = "~> 1.0" }
    random = { source = "hashicorp/random", version = "~> 3.0" }
  }
}

provider "ibm" {
  region = var.region
}

variable "region" { default = "us-south" }
# A Kafka bootstrap address. On IBM Cloud, an Event Streams instance's; see the README.
variable "kafka_bootstrap" {}
# Not used: Databases for PostgreSQL gives its own logins.
variable "db_username" { default = "" }
variable "db_password" {
  default   = ""
  sensitive = true
}
variable "db_name" { default = "" }

resource "random_password" "api_token" {
  length  = 32
  special = false
}

data "ibm_resource_group" "default" {
  is_default = true
}

# --- service instances ---------------------------------------------------

locals {
  instances = {
    cos        = { service = "cloud-object-storage", plan = "standard", location = "global" }
    secrets    = { service = "secrets-manager", plan = "standard", location = var.region }
    events     = { service = "event-notifications", plan = "standard", location = var.region }
    cloudant   = { service = "cloudantnosqldb", plan = "standard", location = var.region }
    postgresql = { service = "databases-for-postgresql", plan = "standard", location = var.region }
    logs       = { service = "logs", plan = "standard", location = var.region }
    monitoring = { service = "sysdig-monitor", plan = "graduated-tier", location = var.region }
  }
}

resource "ibm_resource_instance" "app" {
  for_each          = local.instances
  name              = "refapp-${each.key}"
  service           = each.value.service
  plan              = each.value.plan
  location          = each.value.location
  resource_group_id = data.ibm_resource_group.default.id
}

# --- object storage ------------------------------------------------------

resource "ibm_cos_bucket" "app" {
  for_each             = toset(["orders", "config"])
  bucket_name          = "refapp-${each.key}"
  resource_instance_id = ibm_resource_instance.app["cos"].id
  region_location      = var.region
  storage_class        = "standard"
}

resource "ibm_cos_bucket_object" "config" {
  bucket_crn      = ibm_cos_bucket.app["config"].crn
  bucket_location = var.region
  key             = "config.json"
  content         = jsonencode({ currency = "EUR" })
}

# --- function, behind the topic ------------------------------------------

resource "ibm_code_engine_project" "app" {
  name = "refapp"
}

resource "ibm_code_engine_function" "consume" {
  project_id     = ibm_code_engine_project.app.project_id
  name           = "refapp-consume"
  runtime        = "python-3.11"
  code_reference = "data:text/plain;base64,${filebase64("${path.module}/function/func.py")}"

  run_env_variables {
    type  = "literal"
    name  = "KAFKA_BOOTSTRAP"
    value = var.kafka_bootstrap
  }
  run_env_variables {
    type  = "literal"
    name  = "TOPIC"
    value = "orders"
  }
}

# --- topic ---------------------------------------------------------------

# The provider requires a source to have a description, though its documentation does not say so.
resource "ibm_en_source" "orders" {
  instance_guid = ibm_resource_instance.app["events"].guid
  name          = "refapp-orders"
  description   = "New orders"
  enabled       = true
}

resource "ibm_en_topic" "orders" {
  instance_guid = ibm_resource_instance.app["events"].guid
  name          = "refapp-orders"
  description   = "New orders"

  sources {
    id = ibm_en_source.orders.source_id
    rules {
      enabled           = true
      event_type_filter = "$.*"
    }
  }
}

resource "ibm_en_destination_webhook" "consume" {
  instance_guid = ibm_resource_instance.app["events"].guid
  name          = "refapp-consume"
  description   = "The consume function"
  type          = "webhook"

  config {
    params {
      verb = "post"
      url  = ibm_code_engine_function.consume.endpoint
    }
  }
}

resource "ibm_en_subscription_webhook" "consume" {
  instance_guid  = ibm_resource_instance.app["events"].guid
  name           = "refapp-consume"
  description    = "New orders to the consume function"
  topic_id       = ibm_en_topic.orders.topic_id
  destination_id = ibm_en_destination_webhook.consume.destination_id
}

# --- KV database and relational database ---------------------------------

resource "ibm_cloudant_database" "orders" {
  instance_crn = ibm_resource_instance.app["cloudant"].crn
  db           = "orders"
}

resource "ibm_resource_key" "postgresql" {
  name                 = "refapp-worker"
  resource_instance_id = ibm_resource_instance.app["postgresql"].id
}

# --- secrets -------------------------------------------------------------

resource "ibm_sm_arbitrary_secret" "app" {
  for_each = toset(["api-token", "db"])

  instance_id = ibm_resource_instance.app["secrets"].guid
  region      = var.region
  name        = "refapp-${each.key}"
  payload     = each.key == "api-token" ? random_password.api_token.result : ibm_resource_key.postgresql.credentials_json
}

# --- identities and policies ---------------------------------------------

resource "ibm_iam_service_id" "app" {
  for_each = toset(["service", "worker"])
  name     = "refapp-${each.key}"
}

resource "ibm_iam_service_api_key" "app" {
  for_each       = ibm_iam_service_id.app
  name           = each.value.name
  iam_service_id = each.value.iam_id
}

locals {
  guid = { for k, v in ibm_resource_instance.app : k => v.guid }

  # One policy per grant: a role on one service, narrowed as far as its API allows.
  grants = {
    service-config  = { who = "service", role = "Reader", service = "cloud-object-storage", instance = local.guid.cos, type = "bucket", resource = ibm_cos_bucket.app["config"].bucket_name }
    service-orders  = { who = "service", role = "Writer", service = "cloud-object-storage", instance = local.guid.cos, type = "bucket", resource = ibm_cos_bucket.app["orders"].bucket_name }
    service-token   = { who = "service", role = "Reader", service = "secrets-manager", instance = local.guid.secrets, type = "secret", resource = ibm_sm_arbitrary_secret.app["api-token"].secret_id }
    service-publish = { who = "service", role = "Writer", service = "event-notifications", instance = local.guid.events, type = null, resource = null }
    service-logs    = { who = "service", role = "Writer", service = "logs", instance = null, type = null, resource = null }
    service-metrics = { who = "service", role = "Writer", service = "sysdig-monitor", instance = null, type = null, resource = null }
    worker-config   = { who = "worker", role = "Reader", service = "cloud-object-storage", instance = local.guid.cos, type = "bucket", resource = ibm_cos_bucket.app["config"].bucket_name }
    worker-orders   = { who = "worker", role = "Reader", service = "cloud-object-storage", instance = local.guid.cos, type = "bucket", resource = ibm_cos_bucket.app["orders"].bucket_name }
    worker-db       = { who = "worker", role = "Reader", service = "secrets-manager", instance = local.guid.secrets, type = "secret", resource = ibm_sm_arbitrary_secret.app["db"].secret_id }
    worker-cloudant = { who = "worker", role = "Writer", service = "cloudantnosqldb", instance = null, type = null, resource = null }
    worker-logs     = { who = "worker", role = "Writer", service = "logs", instance = null, type = null, resource = null }
    worker-metrics  = { who = "worker", role = "Writer", service = "sysdig-monitor", instance = null, type = null, resource = null }
  }
}

resource "ibm_iam_service_policy" "app" {
  for_each = local.grants
  iam_id   = ibm_iam_service_id.app[each.value.who].iam_id
  roles    = [each.value.role]

  resources {
    service              = each.value.service
    resource_instance_id = each.value.instance
    resource_type        = each.value.type
    resource             = each.value.resource
  }
}

# --- what the processes are told -----------------------------------------

locals {
  env = {
    REGION        = var.region
    COS_INSTANCE  = ibm_resource_instance.app["cos"].crn
    CONFIG_BUCKET = ibm_cos_bucket.app["config"].bucket_name
    ORDERS_BUCKET = ibm_cos_bucket.app["orders"].bucket_name
    SECRETS_GUID  = local.guid.secrets
    LOGS_GUID     = local.guid.logs
  }
  cloudant_url = "https://${ibm_resource_instance.app["cloudant"].extensions["endpoints.public"]}"
}

output "service" {
  sensitive = true
  value = {
    apikey = ibm_iam_service_api_key.app["service"].apikey
    env = merge(local.env, {
      TOKEN_SECRET = ibm_sm_arbitrary_secret.app["api-token"].secret_id
      EVENTS_GUID  = local.guid.events
      EVENT_SOURCE = ibm_en_source.orders.source_id
    })
  }
}

output "worker" {
  sensitive = true
  value = {
    apikey = ibm_iam_service_api_key.app["worker"].apikey
    env = merge(local.env, {
      DB_SECRET       = ibm_sm_arbitrary_secret.app["db"].secret_id
      CLOUDANT_URL    = local.cloudant_url
      TABLE           = ibm_cloudant_database.orders.db
      TOPIC           = "orders"
      KAFKA_BOOTSTRAP = var.kafka_bootstrap
    })
  }
}

output "check" {
  sensitive = true
  value = {
    env          = local.env
    token_secret = ibm_sm_arbitrary_secret.app["api-token"].secret_id
    db_secret    = ibm_sm_arbitrary_secret.app["db"].secret_id
    cloudant_url = local.cloudant_url
    table        = ibm_cloudant_database.orders.db
  }
}
