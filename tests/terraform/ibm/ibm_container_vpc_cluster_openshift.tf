# verifies(L1): ibm/containers: create_cluster, get_cluster, list_cluster_albs, remove_cluster
resource "ibm_resource_instance" "registry" {
  name     = "mcle-roks-registry"
  service  = "cloud-object-storage"
  plan     = "standard"
  location = "global"
}

resource "ibm_is_vpc" "vpc" {
  name = "mcle-roks-vpc"
}

resource "ibm_is_subnet" "subnet" {
  name                     = "mcle-roks-subnet"
  vpc                      = ibm_is_vpc.vpc.id
  zone                     = "us-south-1"
  total_ipv4_address_count = 256
}

resource "ibm_container_vpc_cluster" "test" {
  name             = "mcle-roks"
  vpc_id           = ibm_is_vpc.vpc.id
  kube_version     = "4.18_openshift"
  flavor           = "bx2.4x16"
  worker_count     = 2
  cos_instance_crn = ibm_resource_instance.registry.id

  zones {
    name      = "us-south-1"
    subnet_id = ibm_is_subnet.subnet.id
  }
}
