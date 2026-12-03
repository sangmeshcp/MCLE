# verifies(L1): oci/objectstorage: CreateBucket, DeleteBucket, GetBucket, GetNamespace, ListRetentionRules

data "oci_objectstorage_namespace" "ns" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
}

resource "oci_objectstorage_bucket" "test" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  namespace      = data.oci_objectstorage_namespace.ns.namespace
  name           = "mcle-bucket"
  freeform_tags = {
    env = "dev"
  }
}
