# verifies(L1): ibm/dnssvcs: create_monitor, get_monitor, delete_monitor, create_pool, get_pool, delete_pool
# verifies(L1): ibm/dnssvcs: create_load_balancer, get_load_balancer, delete_load_balancer

resource "ibm_resource_instance" "dns" {
  name     = "mcle-dns-glb"
  service  = "dns-svcs"
  plan     = "standard-dns"
  location = "global"
}

resource "ibm_dns_zone" "zone" {
  name        = "glb.example.com"
  instance_id = ibm_resource_instance.dns.guid
}

resource "ibm_dns_glb_monitor" "test" {
  name        = "mcle-monitor"
  instance_id = ibm_resource_instance.dns.guid
  type        = "HTTP"
  port        = 8080
  method      = "GET"
  path        = "/health"
  expected_codes = "200"
}

resource "ibm_dns_glb_pool" "test" {
  name        = "mcle-pool"
  instance_id = ibm_resource_instance.dns.guid
  monitor     = ibm_dns_glb_monitor.test.monitor_id
  enabled     = true

  healthy_origins_threshold = 1
  origins {
    name    = "a"
    address = "10.0.0.5"
    enabled = true
  }
}

resource "ibm_dns_glb" "test" {
  name          = "www"
  instance_id   = ibm_resource_instance.dns.guid
  zone_id       = ibm_dns_zone.zone.zone_id
  fallback_pool = ibm_dns_glb_pool.test.pool_id
  default_pools = [ibm_dns_glb_pool.test.pool_id]
}
