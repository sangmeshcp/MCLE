# verifies(L1): ibm/containers: create_cluster, create_worker_pool, delete_worker_pool, get_cluster, get_worker_pool, list_workers
# verifies(L1): ibm/iamidentity: get_token
# verifies(L1): ibm/vpc: create_subnet, create_vpc, delete_subnet, delete_vpc

resource "ibm_is_vpc" "vpc" {
  name = "mcle-pool-vpc"
}

resource "ibm_is_subnet" "one" {
  name                     = "mcle-pool-one"
  vpc                      = ibm_is_vpc.vpc.id
  zone                     = "us-south-1"
  total_ipv4_address_count = 256
}

resource "ibm_is_subnet" "two" {
  name                     = "mcle-pool-two"
  vpc                      = ibm_is_vpc.vpc.id
  zone                     = "us-south-2"
  total_ipv4_address_count = 256
}

resource "ibm_container_vpc_cluster" "cluster" {
  name         = "mcle-pools"
  vpc_id       = ibm_is_vpc.vpc.id
  flavor       = "bx2.4x16"
  worker_count = 1
  wait_till    = "MasterNodeReady"

  zones {
    name      = "us-south-1"
    subnet_id = ibm_is_subnet.one.id
  }
}

resource "ibm_container_vpc_worker_pool" "test" {
  cluster          = ibm_container_vpc_cluster.cluster.id
  worker_pool_name = "extra"
  vpc_id           = ibm_is_vpc.vpc.id
  flavor           = "bx2.4x16"
  worker_count     = 2
  labels = {
    purpose = "batch"
  }

  zones {
    name      = "us-south-1"
    subnet_id = ibm_is_subnet.one.id
  }
  zones {
    name      = "us-south-2"
    subnet_id = ibm_is_subnet.two.id
  }
}
