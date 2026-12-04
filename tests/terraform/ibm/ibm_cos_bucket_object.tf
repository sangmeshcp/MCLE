# verifies(L1): ibm/cos: create_bucket, delete_bucket, delete_object, get_bucket_lifecycle_configuration, get_bucket_protection_configuration, get_bucket_versioning, get_object_lock_configuration, head_bucket, head_object, list_buckets, list_buckets_extended, put_object
# verifies(L1): ibm/cosconfig: get_bucket_config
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

resource "ibm_cos_bucket" "bucket" {
  bucket_name          = "mcle-objects"
  resource_instance_id = ibm_resource_instance.cos.id
  region_location      = "us-south"
  storage_class        = "standard"
}

resource "ibm_cos_bucket_object" "test" {
  bucket_crn      = ibm_cos_bucket.bucket.crn
  bucket_location = ibm_cos_bucket.bucket.region_location
  key             = "config/app.json"
  content         = jsonencode({ greeting = "hello" })
}
