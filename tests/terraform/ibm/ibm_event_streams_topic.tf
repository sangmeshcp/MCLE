# verifies(L1): ibm/resourcecontroller: create_resource_instance, get_resource_instance, delete_resource_instance
resource "ibm_resource_instance" "es" {
  name     = "mcle-event-streams"
  service  = "messagehub"
  plan     = "standard"
  location = "us-south"
}

resource "ibm_event_streams_topic" "test" {
  resource_instance_id = ibm_resource_instance.es.id
  name                 = "mcle-topic"
  partitions           = 3

  config = {
    "retention.ms"   = "3600000"
    "cleanup.policy" = "delete"
  }
}
