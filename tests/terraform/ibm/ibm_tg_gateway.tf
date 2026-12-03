# verifies(L1): ibm/globaltagging: search
# verifies(L1): ibm/iamidentity: get_token
# verifies(L1): ibm/transitgateway: create_transit_gateway, delete_transit_gateway, get_transit_gateway

resource "ibm_tg_gateway" "test" {
  name     = "mcle-tg"
  location = "us-south"
  global   = false
}
