# verifies(L1): ibm/atracker: create_route, create_target, delete_route, delete_target, get_route, get_target
# verifies(L1): ibm/globalcatalog: get_catalog_entry, get_child_objects, list_catalog_entries
# verifies(L1): ibm/globaltagging: search
# verifies(L1): ibm/iamidentity: get_token
# verifies(L1): ibm/resourcecontroller: create_resource_instance, delete_resource_instance, get_resource_instance
# verifies(L1): ibm/resourcemanager: list_resource_groups

resource "ibm_resource_instance" "cos" {
  name     = "mcle-cos"
  service  = "cloud-object-storage"
  plan     = "standard"
  location = "global"
}

resource "ibm_atracker_target" "target" {
  name        = "mcle-target"
  target_type = "cloud_object_storage"
  region      = "us-south"
  cos_endpoint {
    endpoint   = "s3.private.us-south.cloud-object-storage.appdomain.cloud"
    target_crn = ibm_resource_instance.cos.crn
    bucket     = "mcle-at-bucket"
    api_key    = "mcle-dummy-api-key"
  }
}

resource "ibm_atracker_route" "test" {
  name = "mcle-route"
  rules {
    target_ids = [ibm_atracker_target.target.id]
    locations  = ["us-south", "global"]
  }
}
