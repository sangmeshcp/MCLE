# verifies(L1): azure/arm: Resources_CreateOrUpdate, Resources_Get, Resources_Delete
# verifies(L2): azure/applicationgateway: ApplicationGateways_CreateOrUpdate, ApplicationGateways_Get, ApplicationGateways_Delete

resource "azurerm_resource_group" "rg" {
  name     = "mcle-tf"
  location = "eastus"
}

resource "azurerm_virtual_network" "vnet" {
  name                = "mcle-vnet"
  address_space       = ["10.0.0.0/16"]
  location            = azurerm_resource_group.rg.location
  resource_group_name = azurerm_resource_group.rg.name
}

resource "azurerm_subnet" "gw" {
  name                 = "gateway"
  resource_group_name  = azurerm_resource_group.rg.name
  virtual_network_name = azurerm_virtual_network.vnet.name
  address_prefixes     = ["10.0.1.0/24"]
}

resource "azurerm_public_ip" "pip" {
  name                = "mcle-agw-pip"
  resource_group_name = azurerm_resource_group.rg.name
  location            = azurerm_resource_group.rg.location
  allocation_method   = "Static"
  sku                 = "Standard"
}

locals {
  backend_pool  = "backend-pool"
  frontend_port = "http-port"
  frontend_ip   = "frontend-ip"
  http_setting  = "http-setting"
  listener      = "http-listener"
  rule          = "routing-rule"
}

resource "azurerm_application_gateway" "test" {
  name                = "mcle-agw"
  resource_group_name = azurerm_resource_group.rg.name
  location            = azurerm_resource_group.rg.location

  sku {
    name     = "Standard_v2"
    tier     = "Standard_v2"
    capacity = 1
  }

  gateway_ip_configuration {
    name      = "gateway-ip"
    subnet_id = azurerm_subnet.gw.id
  }

  frontend_port {
    name = local.frontend_port
    port = 80
  }

  frontend_ip_configuration {
    name                 = local.frontend_ip
    public_ip_address_id = azurerm_public_ip.pip.id
  }

  backend_address_pool {
    name = local.backend_pool
  }

  backend_http_settings {
    name                  = local.http_setting
    cookie_based_affinity = "Disabled"
    port                  = 80
    protocol              = "Http"
    request_timeout       = 60
  }

  http_listener {
    name                           = local.listener
    frontend_ip_configuration_name = local.frontend_ip
    frontend_port_name             = local.frontend_port
    protocol                       = "Http"
  }

  request_routing_rule {
    name                       = local.rule
    priority                   = 100
    rule_type                  = "Basic"
    http_listener_name         = local.listener
    backend_address_pool_name  = local.backend_pool
    backend_http_settings_name = local.http_setting
  }
}
