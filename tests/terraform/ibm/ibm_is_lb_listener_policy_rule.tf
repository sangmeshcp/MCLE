# verifies(L1): ibm/vpc: create_load_balancer_listener_policy, get_load_balancer_listener_policy, delete_load_balancer_listener_policy, create_load_balancer_listener_policy_rule, get_load_balancer_listener_policy_rule, delete_load_balancer_listener_policy_rule

resource "ibm_is_vpc" "vpc" {
  name = "mcle-lbp-vpc"
}

resource "ibm_is_subnet" "subnet" {
  name                     = "mcle-lbp-subnet"
  vpc                      = ibm_is_vpc.vpc.id
  zone                     = "us-south-1"
  total_ipv4_address_count = 64
}

resource "ibm_is_lb" "lb" {
  name    = "mcle-lbp"
  subnets = [ibm_is_subnet.subnet.id]
}

resource "ibm_is_lb_listener" "listener" {
  lb       = ibm_is_lb.lb.id
  port     = 80
  protocol = "http"
}

resource "ibm_is_lb_listener_policy" "policy" {
  lb       = ibm_is_lb.lb.id
  listener = ibm_is_lb_listener.listener.listener_id
  action   = "reject"
  priority = 2
  name     = "mcle-policy"
}

resource "ibm_is_lb_listener_policy_rule" "test" {
  lb        = ibm_is_lb.lb.id
  listener  = ibm_is_lb_listener.listener.listener_id
  policy    = ibm_is_lb_listener_policy.policy.policy_id
  condition = "equals"
  type      = "header"
  field     = "x-env"
  value     = "test"
}
