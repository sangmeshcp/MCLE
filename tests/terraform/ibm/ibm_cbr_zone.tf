# verifies(L1): ibm/cbr: create_zone, get_zone, delete_zone

resource "ibm_cbr_zone" "test" {
  name        = "mcle-office"
  account_id  = "6d636c65000000000000000000000000"
  description = "office network"
  addresses {
    type  = "ipAddress"
    value = "203.0.113.10"
  }
  addresses {
    type  = "subnet"
    value = "10.0.0.0/8"
  }
}
