terraform {
  required_providers {
    archive = { source = "hashicorp/archive", version = "~> 2.0" }
    azurerm = { source = "hashicorp/azurerm", version = "~> 5.0" }
    random  = { source = "hashicorp/random", version = "~> 3.0" }
  }
}

provider "azurerm" {
  features {}
}

# The PostgreSQL password. MCLE's external database mode takes the server's own.
variable "db_username" { default = "orders_admin" }
variable "db_password" {
  default   = null
  sensitive = true
}
variable "db_name" { default = "orders" }
# Empty on Azure, where the Kafka clients use the Event Hubs namespace.
variable "kafka_bootstrap" { default = "" }

data "azurerm_client_config" "current" {}

resource "random_password" "api_token" {
  length  = 32
  special = false
}

resource "random_password" "db" {
  length  = 24
  special = false
}

resource "azurerm_resource_group" "app" {
  name     = "refapp"
  location = "eastus"
}

locals {
  rg       = azurerm_resource_group.app.name
  location = azurerm_resource_group.app.location
  password = coalesce(var.db_password, random_password.db.result)
}

# --- identities ----------------------------------------------------------

resource "azurerm_user_assigned_identity" "app" {
  for_each            = toset(["service", "worker", "function"])
  name                = "refapp-${each.key}"
  resource_group_name = local.rg
  location            = local.location
}

locals {
  principal = { for name, identity in azurerm_user_assigned_identity.app : name => identity.principal_id }
}

# --- storage, notification, queue, table ---------------------------------

resource "azurerm_storage_account" "app" {
  name                     = "refappstore"
  resource_group_name      = local.rg
  location                 = local.location
  account_tier             = "Standard"
  account_replication_type = "LRS"
}

resource "azurerm_storage_container" "orders" {
  name               = "orders"
  storage_account_id = azurerm_storage_account.app.id
}

resource "azurerm_storage_queue" "orders" {
  name               = "orders"
  storage_account_id = azurerm_storage_account.app.id
}

resource "azurerm_storage_table" "orders" {
  name               = "orders"
  storage_account_id = azurerm_storage_account.app.id
}

resource "azurerm_eventgrid_system_topic" "storage" {
  name                = "refapp-storage"
  resource_group_name = local.rg
  location            = local.location
  source_resource_id  = azurerm_storage_account.app.id
  topic_type          = "Microsoft.Storage.StorageAccounts"
}

resource "azurerm_eventgrid_system_topic_event_subscription" "orders" {
  name                 = "orders-to-queue"
  system_topic         = azurerm_eventgrid_system_topic.storage.name
  resource_group_name  = local.rg
  included_event_types = ["Microsoft.Storage.BlobCreated"]

  subject_filter {
    subject_begins_with = "/blobServices/default/containers/${azurerm_storage_container.orders.name}/"
  }

  storage_queue_endpoint {
    storage_account_id = azurerm_storage_account.app.id
    queue_name         = azurerm_storage_queue.orders.name
  }
}

# --- stream --------------------------------------------------------------

resource "azurerm_eventhub_namespace" "app" {
  name                = "refapp-stream"
  resource_group_name = local.rg
  location            = local.location
  sku                 = "Standard"
}

resource "azurerm_eventhub" "orders" {
  name              = "orders"
  namespace_id      = azurerm_eventhub_namespace.app.id
  partition_count   = 1
  message_retention = 1
}

# --- database ------------------------------------------------------------

resource "azurerm_postgresql_flexible_server" "orders" {
  name                   = "refapp-db"
  resource_group_name    = local.rg
  location               = local.location
  version                = "16"
  sku_name               = "B_Standard_B1ms"
  storage_mb             = 32768
  administrator_login    = var.db_username
  administrator_password = local.password
  zone                   = "1"
}

resource "azurerm_postgresql_flexible_server_database" "orders" {
  name      = var.db_name
  server_id = azurerm_postgresql_flexible_server.orders.id
}

# --- config and secrets --------------------------------------------------

resource "azurerm_key_vault" "app" {
  name                       = "refapp-vault"
  resource_group_name        = local.rg
  location                   = local.location
  tenant_id                  = data.azurerm_client_config.current.tenant_id
  sku_name                   = "standard"
  rbac_authorization_enabled = true
  soft_delete_retention_days = 7
}

resource "azurerm_app_configuration" "app" {
  name                = "refapp-config"
  resource_group_name = local.rg
  location            = local.location
  sku                 = "standard"
}

resource "azurerm_app_configuration_key" "currency" {
  configuration_store_id = azurerm_app_configuration.app.id
  key                    = "orders:currency"
  value                  = "EUR"
}

resource "azurerm_key_vault_secret" "app" {
  for_each = {
    "api-token" = random_password.api_token.result
    "db" = jsonencode({
      username = var.db_username
      password = local.password
      host     = azurerm_postgresql_flexible_server.orders.fqdn
      port     = 5432
      dbname   = var.db_name
    })
  }
  name         = each.key
  value        = each.value
  key_vault_id = azurerm_key_vault.app.id
}

# --- telemetry -----------------------------------------------------------

resource "azurerm_log_analytics_workspace" "app" {
  name                = "refapp-logs"
  resource_group_name = local.rg
  location            = local.location
  sku                 = "PerGB2018"
}

resource "azurerm_application_insights" "app" {
  name                = "refapp-insights"
  resource_group_name = local.rg
  location            = local.location
  workspace_id        = azurerm_log_analytics_workspace.app.id
  application_type    = "web"
}

# --- function ------------------------------------------------------------

data "archive_file" "function" {
  type        = "zip"
  source_dir  = "${path.module}/function"
  output_path = "${path.module}/function.zip"
}

resource "azurerm_service_plan" "app" {
  name                = "refapp-plan"
  resource_group_name = local.rg
  location            = local.location
  os_type             = "Linux"
  sku_name            = "Y1"
}

resource "azurerm_linux_function_app" "consume" {
  name                       = "refapp-consume"
  resource_group_name        = local.rg
  location                   = local.location
  service_plan_id            = azurerm_service_plan.app.id
  storage_account_name       = azurerm_storage_account.app.name
  storage_account_access_key = azurerm_storage_account.app.primary_access_key
  zip_deploy_file            = data.archive_file.function.output_path

  identity {
    type         = "UserAssigned"
    identity_ids = [azurerm_user_assigned_identity.app["function"].id]
  }

  app_settings = {
    WEBSITE_RUN_FROM_PACKAGE       = "1"
    SCM_DO_BUILD_DURING_DEPLOYMENT = "true"
    TOPIC                          = azurerm_eventhub.orders.name
    KAFKA_BOOTSTRAP                = coalesce(var.kafka_bootstrap, "${azurerm_eventhub_namespace.app.name}.servicebus.windows.net:9093")
  }

  site_config {
    application_stack {
      python_version = "3.12"
    }
  }
}

data "azurerm_function_app_host_keys" "consume" {
  name                = azurerm_linux_function_app.consume.name
  resource_group_name = local.rg
}

# --- permissions ---------------------------------------------------------

locals {
  container = azurerm_storage_container.orders.id
  secret    = { for name, secret in azurerm_key_vault_secret.app : name => secret.resource_versionless_id }

  grants = {
    service_writes_blobs    = ["service", "Storage Blob Data Contributor", local.container]
    service_reads_config    = ["service", "App Configuration Data Reader", azurerm_app_configuration.app.id]
    service_reads_api_token = ["service", "Key Vault Secrets User", local.secret["api-token"]]
    worker_reads_blobs      = ["worker", "Storage Blob Data Reader", local.container]
    worker_writes_table     = ["worker", "Storage Table Data Contributor", "${azurerm_storage_account.app.id}/tableServices/default/tables/${azurerm_storage_table.orders.name}"]
    worker_reads_config     = ["worker", "App Configuration Data Reader", azurerm_app_configuration.app.id]
    worker_reads_db_secret  = ["worker", "Key Vault Secrets User", local.secret["db"]]
    function_takes_messages = ["function", "Storage Queue Data Message Processor", azurerm_storage_queue.orders.id]
  }
}

resource "azurerm_role_assignment" "app" {
  for_each             = local.grants
  principal_id         = local.principal[each.value[0]]
  role_definition_name = each.value[1]
  scope                = each.value[2]
}

# --- what the processes are told -----------------------------------------

locals {
  env = {
    TELEMETRY_CONNECTION = azurerm_application_insights.app.connection_string
    CONFIG_ENDPOINT      = azurerm_app_configuration.app.endpoint
    VAULT_URL            = azurerm_key_vault.app.vault_uri
    BLOB_URL             = azurerm_storage_account.app.primary_blob_endpoint
    CONTAINER            = azurerm_storage_container.orders.name
    # The telemetry exporter otherwise calls Microsoft's own hosts for its remote settings.
    APPLICATIONINSIGHTS_CONTROLPLANE_DISABLED  = "true"
    APPLICATIONINSIGHTS_STATSBEAT_DISABLED_ALL = "true"
  }
}

output "service" {
  sensitive = true
  value = {
    client_id = azurerm_user_assigned_identity.app["service"].client_id
    env       = local.env
  }
}

output "worker" {
  sensitive = true
  value = {
    client_id = azurerm_user_assigned_identity.app["worker"].client_id
    env = merge(local.env, {
      TABLE_URL       = azurerm_storage_account.app.primary_table_endpoint
      TABLE           = azurerm_storage_table.orders.name
      TOPIC           = azurerm_eventhub.orders.name
      KAFKA_BOOTSTRAP = coalesce(var.kafka_bootstrap, "${azurerm_eventhub_namespace.app.name}.servicebus.windows.net:9093")
    })
  }
}

# The queue trigger's stand-in; see the README.
output "dispatcher" {
  sensitive = true
  value = {
    client_id = azurerm_user_assigned_identity.app["function"].client_id
    env = {
      QUEUE_URL    = "${azurerm_storage_account.app.primary_queue_endpoint}${azurerm_storage_queue.orders.name}"
      FUNCTION_URL = "https://${azurerm_linux_function_app.consume.default_hostname}/api/consume"
      FUNCTION_KEY = data.azurerm_function_app_host_keys.consume.default_function_key
    }
  }
}

output "check" {
  sensitive = true
  value = {
    vault_url    = azurerm_key_vault.app.vault_uri
    blob_url     = azurerm_storage_account.app.primary_blob_endpoint
    account_key  = azurerm_storage_account.app.primary_access_key
    account      = azurerm_storage_account.app.name
    table_url    = azurerm_storage_account.app.primary_table_endpoint
    workspace_id = azurerm_log_analytics_workspace.app.workspace_id
  }
}
