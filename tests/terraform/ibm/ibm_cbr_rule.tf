# verifies(L1): ibm/cbr: create_rule, get_rule, delete_rule

resource "ibm_cbr_zone" "zone" {
  name       = "mcle-rule-zone"
  account_id = "6d636c65000000000000000000000000"
  addresses {
    type  = "ipRange"
    value = "198.51.100.1-198.51.100.20"
  }
}

resource "ibm_cbr_rule" "test" {
  description      = "resource controller from the office"
  enforcement_mode = "report"
  contexts {
    attributes {
      name  = "networkZoneId"
      value = ibm_cbr_zone.zone.id
    }
  }
  resources {
    attributes {
      name  = "accountId"
      value = "6d636c65000000000000000000000000"
    }
    attributes {
      name  = "serviceName"
      value = "resource-controller"
    }
  }
}
