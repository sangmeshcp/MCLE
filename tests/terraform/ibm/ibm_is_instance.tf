# verifies(L1): ibm/globaltagging: list_tags, search
# verifies(L1): ibm/iamidentity: get_token
# verifies(L1): ibm/vpc: create_instance, create_instance_action, create_key, create_subnet, create_vpc, delete_instance, delete_key, delete_subnet, delete_vpc, get_instance, get_instance_initialization, get_instance_network_interface, get_instance_volume_attachment, get_key, get_subnet, get_subnet_reserved_ip, get_volume, get_vpc, list_images, list_instance_volume_attachments, list_security_groups, list_subnets, list_vpc_address_prefixes

resource "ibm_is_vpc" "vpc" {
  name = "mcle-vpc"
}

resource "ibm_is_subnet" "subnet" {
  name                     = "mcle-subnet"
  vpc                      = ibm_is_vpc.vpc.id
  zone                     = "us-south-1"
  total_ipv4_address_count = 256
}

data "ibm_is_image" "ubuntu" {
  name = "ibm-ubuntu-24-04-minimal-amd64-1"
}

resource "ibm_is_ssh_key" "key" {
  name       = "mcle-key"
  public_key = "ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAABAQDH4M6tbqgmVQnfgLcJwJfbhGqh3iOJ2zl2vBKTmqKwtGr7lBEjDdvgFPHHuY3+3xQtKfVmP27jM+hAYWJPHCC2dT2klNAgaGVbYNMGt2lQ5lROnMsl3NQ/q4IdZSJM6+KnlDGqfKlfI4P1D8KRXaFz5mdrMfXuslPTVi5L0oOhOq8Ql1DRLbrT6dL6tJAs6WP2fBCm1UbUaGVvaHSwhiYn1T9u0CP3sTkFnFMKpcO0XkJ/fXg/GkUj20VvBcexudyPb9zz0JD4ELI+Xe5IYfNGYLHzXUQ2BkGJ1FJWcsvGzHXDWcaztPn2OpJMcZbQEMqi9Wld6/Om7ylRm0GABnVP mcle"
}

resource "ibm_is_instance" "test" {
  name    = "mcle-vsi"
  image   = data.ibm_is_image.ubuntu.id
  profile = "bx2-2x8"
  vpc     = ibm_is_vpc.vpc.id
  zone    = "us-south-1"
  keys    = [ibm_is_ssh_key.key.id]

  primary_network_interface {
    subnet = ibm_is_subnet.subnet.id
  }
}
