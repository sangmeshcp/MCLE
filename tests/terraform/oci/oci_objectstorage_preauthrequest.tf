# verifies(L1): oci/objectstorage: CreatePreauthenticatedRequest, DeletePreauthenticatedRequest, GetPreauthenticatedRequest

data "oci_objectstorage_namespace" "ns" {}

resource "oci_objectstorage_bucket" "b" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  namespace      = data.oci_objectstorage_namespace.ns.namespace
  name           = "mcle-par"
}

resource "oci_objectstorage_preauthrequest" "test" {
  namespace    = data.oci_objectstorage_namespace.ns.namespace
  bucket       = oci_objectstorage_bucket.b.name
  name         = "upload"
  access_type  = "AnyObjectWrite"
  time_expires = "2099-01-01T00:00:00Z"
}
