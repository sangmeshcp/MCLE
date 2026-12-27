# verifies(L1): ibm/cis: create_zone, create_dns_record, get_dns_record, update_dns_record, delete_dns_record
resource "ibm_resource_instance" "cis" {
  name     = "mcle-cis-records"
  service  = "internet-svcs"
  plan     = "standard-next"
  location = "global"
}

resource "ibm_cis_domain" "test" {
  cis_id = ibm_resource_instance.cis.id
  domain = "mcle-records.example"
}

resource "ibm_cis_dns_record" "a" {
  cis_id    = ibm_resource_instance.cis.id
  domain_id = ibm_cis_domain.test.id
  name      = "www"
  type      = "A"
  content   = "192.0.2.10"
  ttl       = 900
}

resource "ibm_cis_dns_record" "mx" {
  cis_id    = ibm_resource_instance.cis.id
  domain_id = ibm_cis_domain.test.id
  name      = "mcle-records.example"
  type      = "MX"
  content   = "mail.mcle-records.example"
  priority  = 10
}

resource "ibm_cis_dns_record" "srv" {
  cis_id    = ibm_resource_instance.cis.id
  domain_id = ibm_cis_domain.test.id
  type      = "SRV"
  # The provider keeps the name the API returns, so leaving it out would plan a change.
  name = "_sip._udp.voip"
  data = {
    name     = "voip"
    service  = "_sip"
    proto    = "_udp"
    priority = 1
    weight   = 2
    port     = 5060
    target   = "www.mcle-records.example"
  }
}
