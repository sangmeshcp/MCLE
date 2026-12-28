# verifies(L1): ibm/vpc: create_instance_group_manager, get_instance_group_manager, delete_instance_group_manager, create_instance_group_manager_policy, get_instance_group_manager_policy, delete_instance_group_manager_policy

resource "ibm_is_vpc" "vpc" {
  name = "mcle-ig-vpc"
}

resource "ibm_is_subnet" "subnet" {
  name                     = "mcle-ig-subnet"
  vpc                      = ibm_is_vpc.vpc.id
  zone                     = "us-south-1"
  total_ipv4_address_count = 64
}

data "ibm_is_image" "image" {
  name = "ibm-ubuntu-24-04-minimal-amd64-1"
}

resource "ibm_is_instance_template" "template" {
  name    = "mcle-ig-template"
  image   = data.ibm_is_image.image.id
  profile = "bx2-2x8"
  vpc     = ibm_is_vpc.vpc.id
  zone    = "us-south-1"
  keys    = []
  primary_network_interface {
    subnet = ibm_is_subnet.subnet.id
  }
}

resource "ibm_is_instance_group" "test" {
  name              = "mcle-group"
  instance_template = ibm_is_instance_template.template.id
  instance_count    = 2
  subnets           = [ibm_is_subnet.subnet.id]
}

resource "ibm_is_instance_group_manager" "manager" {
  name                 = "mcle-manager"
  instance_group       = ibm_is_instance_group.test.id
  manager_type         = "autoscale"
  enable_manager       = true
  max_membership_count = 3
  min_membership_count = 2
}

resource "ibm_is_instance_group_manager_policy" "policy" {
  name                   = "mcle-policy"
  instance_group         = ibm_is_instance_group.test.id
  instance_group_manager = ibm_is_instance_group_manager.manager.manager_id
  metric_type            = "cpu"
  metric_value           = 70
  policy_type            = "target"
}
