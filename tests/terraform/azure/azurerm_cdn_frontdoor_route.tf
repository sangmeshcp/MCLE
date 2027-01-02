# verifies(L1): azure/cdn: Profiles_Create, Profiles_Get, Profiles_Delete, AFDEndpoints_Create, AFDEndpoints_Get, AFDEndpoints_Delete, AFDOriginGroups_Create, AFDOriginGroups_Get, AFDOrigins_Create, AFDOrigins_Get, RuleSets_Create, RuleSets_Get, Rules_Create, Rules_Get, Routes_Create, Routes_Get, Routes_Delete

resource "azurerm_resource_group" "rg" {
  name     = "mcle-tf"
  location = "eastus"
}

resource "azurerm_cdn_frontdoor_profile" "test" {
  name                = "mcle-fd"
  resource_group_name = azurerm_resource_group.rg.name
  sku_name            = "Standard_AzureFrontDoor"
}

resource "azurerm_cdn_frontdoor_endpoint" "test" {
  name                     = "mcle-endpoint"
  cdn_frontdoor_profile_id = azurerm_cdn_frontdoor_profile.test.id
}

resource "azurerm_cdn_frontdoor_origin_group" "test" {
  name                     = "mcle-origins"
  cdn_frontdoor_profile_id = azurerm_cdn_frontdoor_profile.test.id
  load_balancing {}
}

resource "azurerm_cdn_frontdoor_origin" "test" {
  name                           = "mcle-origin"
  cdn_frontdoor_origin_group_id  = azurerm_cdn_frontdoor_origin_group.test.id
  enabled                        = true
  certificate_name_check_enabled = true
  host_name                      = "origin.example.com"
}

resource "azurerm_cdn_frontdoor_rule_set" "test" {
  name                     = "mclerules"
  cdn_frontdoor_profile_id = azurerm_cdn_frontdoor_profile.test.id
}

resource "azurerm_cdn_frontdoor_rule" "test" {
  name                      = "mclerule"
  cdn_frontdoor_rule_set_id = azurerm_cdn_frontdoor_rule_set.test.id
  order                     = 1

  actions {
    modify_response_header {
      operator     = "Append"
      header_name  = "x-mcle"
      header_value = "1"
    }
  }

  depends_on = [azurerm_cdn_frontdoor_origin.test]
}

resource "azurerm_cdn_frontdoor_route" "test" {
  name                          = "mcle-route"
  cdn_frontdoor_endpoint_id     = azurerm_cdn_frontdoor_endpoint.test.id
  cdn_frontdoor_origin_group_id = azurerm_cdn_frontdoor_origin_group.test.id
  cdn_frontdoor_origin_ids      = [azurerm_cdn_frontdoor_origin.test.id]
  cdn_frontdoor_rule_set_ids    = [azurerm_cdn_frontdoor_rule_set.test.id]
  patterns_to_match             = ["/*"]
  supported_protocols           = ["Http", "Https"]
}
