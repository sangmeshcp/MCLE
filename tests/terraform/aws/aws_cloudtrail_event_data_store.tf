# verifies(L1): aws/cloudtrail: CreateEventDataStore, GetEventDataStore, DeleteEventDataStore

resource "aws_cloudtrail_event_data_store" "this" {
  name                           = "mcle-tf"
  retention_period               = 30
  termination_protection_enabled = false
  multi_region_enabled           = false
  tags                           = { env = "test" }
}
