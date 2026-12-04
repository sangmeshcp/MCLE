# verifies(L1): ibm/globaltagging: list_tags, search
# verifies(L1): ibm/iamidentity: get_token
# verifies(L1): ibm/vpc: create_load_balancer, create_load_balancer_pool, create_load_balancer_pool_member, create_subnet, create_vpc, delete_load_balancer, delete_load_balancer_pool, delete_load_balancer_pool_member, delete_subnet, delete_vpc, get_load_balancer, get_load_balancer_pool, get_load_balancer_pool_member, get_subnet, get_vpc, list_security_groups, list_subnets, list_vpc_address_prefixes

resource "ibm_is_vpc" "vpc" {
  name = "mcle-vpc"
}

resource "ibm_is_subnet" "subnet" {
  name                     = "mcle-subnet"
  vpc                      = ibm_is_vpc.vpc.id
  zone                     = "us-south-1"
  total_ipv4_address_count = 256
}

resource "ibm_is_lb" "lb" {
  name    = "mcle-lb"
  subnets = [ibm_is_subnet.subnet.id]
}

resource "ibm_is_lb_pool" "pool" {
  name           = "mcle-pool"
  lb             = ibm_is_lb.lb.id
  algorithm      = "round_robin"
  protocol       = "http"
  health_delay   = 60
  health_retries = 5
  health_timeout = 30
  health_type    = "http"
}

resource "ibm_is_lb_pool_member" "test" {
  lb             = ibm_is_lb.lb.id
  pool           = element(split("/", ibm_is_lb_pool.pool.id), 1)
  port           = 8080
  target_address = "10.240.0.10"
  weight         = 50
}
