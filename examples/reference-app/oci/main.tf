terraform {
  required_providers {
    oci    = { source = "oracle/oci", version = "~> 9.0" }
    random = { source = "hashicorp/random", version = "~> 3.0" }
  }
}

provider "oci" {
  region = var.region
}

variable "region" { default = "us-ashburn-1" }
variable "tenancy_ocid" { default = "ocid1.tenancy.oc1..mcle" }

# An OCI Functions image built from `function/`. Empty runs the source on MCLE; see the README.
variable "function_image" { default = "" }

# The MySQL administrator. MCLE's external database mode takes the server's own.
variable "db_username" { default = "orders" }
variable "db_password" {
  default   = null
  sensitive = true
}
variable "db_name" { default = "orders" }
# Empty on OCI, where the Kafka clients use the stream pool's endpoint.
variable "kafka_bootstrap" { default = "" }

resource "random_password" "api_token" {
  length  = 32
  special = false
}

resource "random_password" "db" {
  length           = 24
  min_lower        = 1
  min_upper        = 1
  min_numeric      = 1
  min_special      = 1
  override_special = "_-"
}

resource "oci_identity_compartment" "app" {
  compartment_id = var.tenancy_ocid
  name           = "refapp"
  description    = "Reference app"
  enable_delete  = true
}

locals {
  compartment = oci_identity_compartment.app.id
  password    = coalesce(var.db_password, random_password.db.result)
  namespace   = data.oci_objectstorage_namespace.current.namespace
  bootstrap   = coalesce(var.kafka_bootstrap, "cell-1.streaming.${var.region}.oci.oraclecloud.com:9092")
}

data "oci_objectstorage_namespace" "current" {
  compartment_id = var.tenancy_ocid
}

# --- network -------------------------------------------------------------

resource "oci_core_vcn" "app" {
  compartment_id = local.compartment
  cidr_blocks    = ["10.0.0.0/16"]
}

resource "oci_core_subnet" "app" {
  compartment_id = local.compartment
  vcn_id         = oci_core_vcn.app.id
  cidr_block     = "10.0.1.0/24"
}

# --- object storage, events, topic ---------------------------------------

resource "oci_objectstorage_bucket" "orders" {
  compartment_id        = local.compartment
  namespace             = local.namespace
  name                  = "refapp-orders"
  object_events_enabled = true
}

resource "oci_objectstorage_bucket" "config" {
  compartment_id = local.compartment
  namespace      = local.namespace
  name           = "refapp-config"
}

resource "oci_objectstorage_object" "config" {
  namespace = local.namespace
  bucket    = oci_objectstorage_bucket.config.name
  object    = "config.json"
  content   = jsonencode({ currency = "EUR" })
}

resource "oci_ons_notification_topic" "orders" {
  compartment_id = local.compartment
  name           = "refapp-orders"
}

resource "oci_events_rule" "orders" {
  compartment_id = local.compartment
  display_name   = "refapp-orders"
  is_enabled     = true
  condition = jsonencode({
    eventType = ["com.oraclecloud.objectstorage.createobject"]
    data      = { additionalDetails = { bucketName = oci_objectstorage_bucket.orders.name } }
  })

  actions {
    actions {
      action_type = "ONS"
      is_enabled  = true
      topic_id    = oci_ons_notification_topic.orders.id
    }
  }
}

resource "oci_ons_subscription" "consume" {
  compartment_id = local.compartment
  topic_id       = oci_ons_notification_topic.orders.id
  protocol       = "ORACLE_FUNCTIONS"
  endpoint       = oci_functions_function.consume.id
}

# --- function ------------------------------------------------------------

resource "oci_functions_application" "app" {
  compartment_id = local.compartment
  display_name   = "refapp"
  subnet_ids     = [oci_core_subnet.app.id]
}

resource "oci_functions_function" "consume" {
  application_id     = oci_functions_application.app.id
  display_name       = "refapp-consume"
  image              = coalesce(var.function_image, "data:text/x-python;base64,${filebase64("${path.module}/function/func.py")}")
  memory_in_mbs      = 256
  timeout_in_seconds = 60
  config = {
    KAFKA_BOOTSTRAP = local.bootstrap
    TOPIC           = oci_streaming_stream.orders.name
  }
}

# --- stream, KV table, database ------------------------------------------

resource "oci_streaming_stream_pool" "app" {
  compartment_id = local.compartment
  name           = "refapp"
}

resource "oci_streaming_stream" "orders" {
  name               = "orders"
  partitions         = 1
  retention_in_hours = 24
  stream_pool_id     = oci_streaming_stream_pool.app.id
}

resource "oci_nosql_table" "orders" {
  compartment_id = local.compartment
  name           = "orders"
  ddl_statement  = "CREATE TABLE orders (id STRING, item STRING, amount INTEGER, currency STRING, PRIMARY KEY (id))"

  table_limits {
    max_read_units     = 10
    max_write_units    = 10
    max_storage_in_gbs = 1
  }
}

data "oci_identity_availability_domains" "current" {
  compartment_id = var.tenancy_ocid
}

resource "oci_mysql_mysql_db_system" "orders" {
  compartment_id      = local.compartment
  display_name        = "refapp-db"
  availability_domain = data.oci_identity_availability_domains.current.availability_domains[0].name
  subnet_id           = oci_core_subnet.app.id
  shape_name          = "MySQL.2"
  admin_username      = var.db_username
  admin_password      = local.password
}

# --- secrets -------------------------------------------------------------

resource "oci_kms_vault" "app" {
  compartment_id = local.compartment
  display_name   = "refapp"
  vault_type     = "DEFAULT"
}

resource "oci_kms_key" "app" {
  compartment_id      = local.compartment
  display_name        = "refapp"
  management_endpoint = oci_kms_vault.app.management_endpoint

  key_shape {
    algorithm = "AES"
    length    = 32
  }
}

resource "oci_vault_secret" "app" {
  for_each = toset(["api-token", "db"])

  compartment_id = local.compartment
  vault_id       = oci_kms_vault.app.id
  key_id         = oci_kms_key.app.id
  secret_name    = "refapp-${each.key}"

  secret_content {
    content_type = "BASE64"
    content = base64encode(each.key == "api-token" ? random_password.api_token.result : jsonencode({
      username = var.db_username
      password = local.password
      host     = oci_mysql_mysql_db_system.orders.endpoints[0].hostname
      port     = oci_mysql_mysql_db_system.orders.endpoints[0].port
      dbname   = var.db_name
    }))
  }
}

# --- telemetry -----------------------------------------------------------

resource "oci_logging_log_group" "app" {
  compartment_id = local.compartment
  display_name   = "refapp"
}

resource "oci_logging_log" "app" {
  display_name = "refapp"
  log_group_id = oci_logging_log_group.app.id
  log_type     = "CUSTOM"
  is_enabled   = true
}

# --- identities and policy -----------------------------------------------

# The service and the worker sign as users of their own groups. On OCI hosts they would be
# instance or resource principals in dynamic groups; see the README.
resource "oci_identity_user" "app" {
  for_each       = toset(["service", "worker"])
  compartment_id = var.tenancy_ocid
  name           = "refapp-${each.key}"
  description    = "Reference app ${each.key}"
  email          = "refapp-${each.key}@example.com"
}

resource "oci_identity_group" "app" {
  for_each       = oci_identity_user.app
  compartment_id = var.tenancy_ocid
  name           = each.value.name
  description    = each.value.description
}

resource "oci_identity_user_group_membership" "app" {
  for_each = oci_identity_user.app
  user_id  = each.value.id
  group_id = oci_identity_group.app[each.key].id
}

locals {
  in_app = "in compartment ${oci_identity_compartment.app.name}"
  telemetry = [for name, group in oci_identity_group.app : [
    "Allow group ${group.name} to use log-content ${local.in_app} where target.loggroup.id = '${oci_logging_log_group.app.id}'",
    "Allow group ${group.name} to use metrics ${local.in_app}",
  ]]
  service = "Allow group ${oci_identity_group.app["service"].name} to"
  worker  = "Allow group ${oci_identity_group.app["worker"].name} to"
}

resource "oci_identity_policy" "app" {
  compartment_id = var.tenancy_ocid
  name           = "refapp"
  description    = "Least privilege for the reference app"
  statements = concat(flatten(local.telemetry), [
    "${local.service} read objects ${local.in_app} where target.bucket.name = '${oci_objectstorage_bucket.config.name}'",
    "${local.service} manage objects ${local.in_app} where all {target.bucket.name = '${oci_objectstorage_bucket.orders.name}', request.permission = 'OBJECT_CREATE'}",
    "${local.service} read secret-bundles ${local.in_app} where target.secret.id = '${oci_vault_secret.app["api-token"].id}'",
    "${local.worker} read objects ${local.in_app} where any {target.bucket.name = '${oci_objectstorage_bucket.orders.name}', target.bucket.name = '${oci_objectstorage_bucket.config.name}'}",
    "${local.worker} use nosql-rows ${local.in_app} where target.nosql-table.name = '${oci_nosql_table.orders.name}'",
    "${local.worker} read secret-bundles ${local.in_app} where target.secret.id = '${oci_vault_secret.app["db"].id}'",
  ])
}

# --- what the processes are told -----------------------------------------

locals {
  env = {
    REGION        = var.region
    NAMESPACE     = local.namespace
    COMPARTMENT   = local.compartment
    CONFIG_BUCKET = oci_objectstorage_bucket.config.name
    ORDERS_BUCKET = oci_objectstorage_bucket.orders.name
    LOG_ID        = oci_logging_log.app.id
  }
}

output "service" {
  value = {
    user = oci_identity_user.app["service"].id
    env  = merge(local.env, { TOKEN_SECRET = oci_vault_secret.app["api-token"].id })
  }
}

output "worker" {
  value = {
    user = oci_identity_user.app["worker"].id
    env = merge(local.env, {
      DB_SECRET       = oci_vault_secret.app["db"].id
      TABLE           = oci_nosql_table.orders.name
      TOPIC           = oci_streaming_stream.orders.name
      KAFKA_BOOTSTRAP = local.bootstrap
    })
  }
}

output "check" {
  value = {
    env          = local.env
    token_secret = oci_vault_secret.app["api-token"].id
    db_secret    = oci_vault_secret.app["db"].id
    table        = oci_nosql_table.orders.name
  }
}
