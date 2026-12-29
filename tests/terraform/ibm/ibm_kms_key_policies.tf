# verifies(L1): ibm/kms: create_key_alias, delete_key_alias, put_policy, get_policy, put_instance_policy, get_instance_policy

resource "ibm_resource_instance" "kms" {
  name     = "mcle-kms-pol"
  service  = "kms"
  plan     = "tiered-pricing"
  location = "us-south"
}

resource "ibm_kms_key" "key" {
  instance_id  = ibm_resource_instance.kms.guid
  key_name     = "mcle-key"
  standard_key = false
}

resource "ibm_kms_key_alias" "test" {
  instance_id = ibm_resource_instance.kms.guid
  alias       = "mcle-alias"
  key_id      = ibm_kms_key.key.key_id
}

resource "ibm_kms_key_policies" "test" {
  instance_id = ibm_resource_instance.kms.guid
  key_id      = ibm_kms_key.key.key_id
  rotation {
    interval_month = 3
  }
}

resource "ibm_kms_instance_policies" "test" {
  instance_id = ibm_resource_instance.kms.guid
  metrics {
    enabled = true
  }
}
