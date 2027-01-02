# verifies(L1): azure/firewall: FirewallPolicies_CreateOrUpdate, FirewallPolicies_Get, FirewallPolicies_Delete, FirewallPolicyRuleCollectionGroups_CreateOrUpdate, FirewallPolicyRuleCollectionGroups_Get, FirewallPolicyRuleCollectionGroups_Delete, AzureFirewalls_CreateOrUpdate, AzureFirewalls_Get, AzureFirewalls_Delete

resource "azurerm_resource_group" "rg" {
  name     = "mcle-tf"
  location = "eastus"
}

resource "azurerm_virtual_network" "vnet" {
  name                = "mcle-vnet"
  location            = azurerm_resource_group.rg.location
  resource_group_name = azurerm_resource_group.rg.name
  address_space       = ["10.0.0.0/16"]
}

resource "azurerm_subnet" "firewall" {
  name                 = "AzureFirewallSubnet"
  resource_group_name  = azurerm_resource_group.rg.name
  virtual_network_name = azurerm_virtual_network.vnet.name
  address_prefixes     = ["10.0.1.0/26"]
}

resource "azurerm_public_ip" "egress" {
  name                = "mcle-egress"
  location            = azurerm_resource_group.rg.location
  resource_group_name = azurerm_resource_group.rg.name
  allocation_method   = "Static"
  sku                 = "Standard"
}

resource "azurerm_firewall_policy" "test" {
  name                = "mcle-policy"
  location            = azurerm_resource_group.rg.location
  resource_group_name = azurerm_resource_group.rg.name
}

resource "azurerm_firewall_policy_rule_collection_group" "test" {
  name               = "mcle-rules"
  firewall_policy_id = azurerm_firewall_policy.test.id
  priority           = 200

  network_rule_collection {
    name     = "dns"
    priority = 300
    action   = "Allow"
    rule {
      name                  = "dns"
      protocols             = ["UDP"]
      source_addresses      = ["10.0.0.0/24"]
      destination_addresses = ["1.1.1.1"]
      destination_ports     = ["53"]
    }
  }

  application_rule_collection {
    name     = "web"
    priority = 400
    action   = "Allow"
    rule {
      name              = "web"
      source_addresses  = ["10.0.0.0/24"]
      destination_fqdns = ["example.com"]
      protocols {
        type = "Https"
        port = 443
      }
    }
  }
}

resource "azurerm_firewall" "test" {
  name                = "mcle-firewall"
  location            = azurerm_resource_group.rg.location
  resource_group_name = azurerm_resource_group.rg.name
  sku_name            = "AZFW_VNet"
  sku_tier            = "Standard"
  firewall_policy_id  = azurerm_firewall_policy.test.id

  ip_configuration {
    name                 = "ip"
    subnet_id            = azurerm_subnet.firewall.id
    public_ip_address_id = azurerm_public_ip.egress.id
  }

  depends_on = [azurerm_firewall_policy_rule_collection_group.test]
}
