# verifies(L1): ibm/globalcatalog: get_catalog_entry, get_child_objects, list_catalog_entries
# verifies(L1): ibm/globaltagging: search
# verifies(L1): ibm/iamidentity: get_token
# verifies(L1): ibm/iampolicymanagement: list_roles
# verifies(L1): ibm/resourcecontroller: create_resource_instance, create_resource_key, delete_resource_instance, delete_resource_key, get_resource_instance, get_resource_key
# verifies(L1): ibm/resourcemanager: list_resource_groups

resource "ibm_resource_instance" "test" {
  name     = "mcle-cos"
  service  = "cloud-object-storage"
  plan     = "standard"
  location = "global"
}

resource "ibm_resource_key" "test" {
  name                 = "mcle-key"
  role                 = "Writer"
  resource_instance_id = ibm_resource_instance.test.id
  parameters           = { HMAC = true }
}
