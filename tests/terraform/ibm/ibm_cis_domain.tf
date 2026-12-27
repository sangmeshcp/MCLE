# verifies(L1): ibm/cis: create_zone, get_zone, delete_zone
resource "ibm_resource_instance" "cis" {
  name     = "mcle-cis"
  service  = "internet-svcs"
  plan     = "standard-next"
  location = "global"
}

resource "ibm_cis_domain" "test" {
  cis_id = ibm_resource_instance.cis.id
  domain = "mcle-domain.example"
}
