# verifies(L1): ibm/containerregistry: create_namespace, set_retention_policy, get_retention_policy

resource "ibm_cr_namespace" "test" {
  name = "mcle-retained"
}

resource "ibm_cr_retention_policy" "test" {
  namespace       = ibm_cr_namespace.test.id
  images_per_repo = 10
}
