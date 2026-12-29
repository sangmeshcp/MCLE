# verifies(L1): azure/datafactory: Factories_CreateOrUpdate, Factories_Get, Factories_Delete, Pipelines_CreateOrUpdate, Pipelines_Get, Pipelines_Delete
# verifies(L1): azure/datafactory: LinkedServices_CreateOrUpdate, Datasets_CreateOrUpdate, Triggers_CreateOrUpdate, Triggers_Start, Triggers_Stop

resource "azurerm_resource_group" "rg" {
  name     = "mcle-tf"
  location = "eastus"
}

resource "azurerm_data_factory" "factory" {
  name                = "mcle-tf-adf"
  resource_group_name = azurerm_resource_group.rg.name
  location            = azurerm_resource_group.rg.location
}

resource "azurerm_data_factory_pipeline" "pipeline" {
  name            = "copy"
  data_factory_id = azurerm_data_factory.factory.id
}

resource "azurerm_data_factory_linked_service_web" "web" {
  name                = "web"
  data_factory_id     = azurerm_data_factory.factory.id
  authentication_type = "Anonymous"
  url                 = "https://example.com"
}

resource "azurerm_data_factory_dataset_delimited_text" "csv" {
  name                = "csv"
  data_factory_id     = azurerm_data_factory.factory.id
  linked_service_name = azurerm_data_factory_linked_service_web.web.name
  http_server_location {
    relative_url = "/files"
    path         = "in"
    filename     = "data.csv"
  }
}

resource "azurerm_data_factory_trigger_schedule" "daily" {
  name            = "daily"
  data_factory_id = azurerm_data_factory.factory.id
  pipeline_name   = azurerm_data_factory_pipeline.pipeline.name
  frequency       = "Day"
  interval        = 1
}
