# verifies(L1): oci/core: CreateSubnet, CreateVcn, DeleteSubnet, DeleteVcn, GetSubnet, GetVcn
# verifies(L1): oci/loadbalancer: CreateBackend, CreateBackendSet, CreateLoadBalancer, DeleteBackend, DeleteBackendSet, DeleteLoadBalancer, GetBackend, GetBackendSet, GetLoadBalancer, GetWorkRequest

resource "oci_core_vcn" "net" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  cidr_blocks    = ["10.0.0.0/16"]
}

resource "oci_core_subnet" "net" {
  compartment_id = oci_core_vcn.net.compartment_id
  vcn_id         = oci_core_vcn.net.id
  cidr_block     = "10.0.1.0/24"
}

resource "oci_load_balancer_load_balancer" "lb" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  display_name   = "mcle-lb"
  shape          = "flexible"
  subnet_ids     = [oci_core_subnet.net.id]

  shape_details {
    minimum_bandwidth_in_mbps = 10
    maximum_bandwidth_in_mbps = 100
  }
}

resource "oci_load_balancer_backend_set" "web" {
  load_balancer_id = oci_load_balancer_load_balancer.lb.id
  name             = "web"
  policy           = "ROUND_ROBIN"

  health_checker {
    protocol = "HTTP"
    port     = 80
    url_path = "/healthz"
  }
}

resource "oci_load_balancer_backend" "test" {
  load_balancer_id = oci_load_balancer_load_balancer.lb.id
  backendset_name  = oci_load_balancer_backend_set.web.name
  ip_address       = "10.0.1.10"
  port             = 8080
  weight           = 2
}
