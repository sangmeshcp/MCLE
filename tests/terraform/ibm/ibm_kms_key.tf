# verifies(L1): ibm/globalcatalog: get_catalog_entry, get_child_objects, list_catalog_entries
# verifies(L1): ibm/globaltagging: search
# verifies(L1): ibm/iamidentity: get_token
# verifies(L1): ibm/kms: create_key, create_key_ring, delete_key, delete_key_ring, get_key, list_key_registrations, list_key_rings
# verifies(L1): ibm/resourcecontroller: create_resource_instance, delete_resource_instance, get_resource_instance
# verifies(L1): ibm/resourcemanager: list_resource_groups

resource "ibm_resource_instance" "kms" {
  name     = "mcle-kms"
  service  = "kms"
  plan     = "tiered-pricing"
  location = "us-south"
}

resource "ibm_kms_key_rings" "ring" {
  instance_id = ibm_resource_instance.kms.guid
  key_ring_id = "mcle-ring"
}

resource "ibm_kms_key" "test" {
  instance_id  = ibm_resource_instance.kms.guid
  key_ring_id  = ibm_kms_key_rings.ring.key_ring_id
  key_name     = "mcle-root-key"
  standard_key = false
  force_delete = true
}
