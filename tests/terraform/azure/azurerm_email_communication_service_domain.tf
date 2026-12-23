# verifies(L1): azure/communication: EmailServices_CreateOrUpdate, EmailServices_Get, EmailServices_Delete
# verifies(L1): azure/communication: Domains_CreateOrUpdate, Domains_Get, Domains_Delete
resource "azurerm_resource_group" "rg" {
  name     = "tf-acs-email"
  location = "eastus"
}

resource "azurerm_email_communication_service" "email" {
  name                = "tf-mail-one"
  resource_group_name = azurerm_resource_group.rg.name
  data_location       = "Europe"
}

resource "azurerm_email_communication_service_domain" "domain" {
  name              = "tf.example"
  email_service_id  = azurerm_email_communication_service.email.id
  domain_management = "CustomerManaged"
}

output "from" {
  value = azurerm_email_communication_service_domain.domain.from_sender_domain
}
