# verifies(L1): ibm/containers: create_cluster, get_cluster, list_cluster_albs, remove_cluster, set_worker_pool_taints
# verifies(L1): ibm/globaltagging: search
# verifies(L1): ibm/iamidentity: get_token
# verifies(L1): ibm/vpc: create_subnet, create_vpc, delete_subnet, delete_vpc, list_load_balancers

resource "ibm_is_vpc" "vpc" {
  name = "mcle-iks-vpc"
}

resource "ibm_is_subnet" "subnet" {
  name                     = "mcle-iks-subnet"
  vpc                      = ibm_is_vpc.vpc.id
  zone                     = "us-south-1"
  total_ipv4_address_count = 256
}

resource "ibm_container_vpc_cluster" "test" {
  name         = "mcle-cluster"
  vpc_id       = ibm_is_vpc.vpc.id
  flavor       = "bx2.4x16"
  worker_count = 2

  zones {
    name      = "us-south-1"
    subnet_id = ibm_is_subnet.subnet.id
  }
}
