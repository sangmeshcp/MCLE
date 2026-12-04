# verifies(L1): ibm/globalcatalog: get_catalog_entry, get_child_objects, list_catalog_entries
# verifies(L1): ibm/globaltagging: attach_tag, detach_tag, search
# verifies(L1): ibm/iamidentity: get_token
# verifies(L1): ibm/resourcecontroller: create_resource_instance, delete_resource_instance, get_resource_instance
# verifies(L1): ibm/resourcemanager: create_resource_group, delete_resource_group, get_resource_group

resource "ibm_resource_group" "rg" {
  name = "mcle-tagged"
}

resource "ibm_resource_instance" "kms" {
  name              = "mcle-tagged-kms"
  service           = "kms"
  plan              = "tiered-pricing"
  location          = "us-south"
  resource_group_id = ibm_resource_group.rg.id
}

resource "ibm_resource_tag" "test" {
  resource_id = ibm_resource_instance.kms.crn
  tags        = ["env:test", "team:platform"]
}
