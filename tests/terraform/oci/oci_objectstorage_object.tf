# verifies(L1): oci/objectstorage: CreateBucket, DeleteBucket, DeleteObject, GetBucket, GetNamespace, GetObject, ListRetentionRules, PutObject

data "oci_objectstorage_namespace" "ns" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
}

resource "oci_objectstorage_bucket" "b" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  namespace      = data.oci_objectstorage_namespace.ns.namespace
  name           = "mcle-objects"
}

resource "oci_objectstorage_object" "test" {
  namespace    = oci_objectstorage_bucket.b.namespace
  bucket       = oci_objectstorage_bucket.b.name
  object       = "dir/hello.txt"
  content      = "hello from mcle"
  content_type = "text/plain"
  metadata = {
    owner = "mcle"
  }
}
