# verifies(L1): ibm/logs-router: create_target, get_target, delete_target
resource "ibm_resource_instance" "logs" {
  name     = "mcle-router-logs"
  service  = "logs"
  plan     = "standard"
  location = "us-south"
}

resource "ibm_logs_router_target" "test" {
  name            = "mcle-target"
  destination_crn = ibm_resource_instance.logs.id
}
