# verifies(L1): ibm/vpc: create_endpoint_gateway, get_endpoint_gateway, delete_endpoint_gateway

resource "ibm_is_vpc" "vpc" {
  name = "mcle-egw-vpc"
}

resource "ibm_is_subnet" "subnet" {
  name                     = "mcle-egw-subnet"
  vpc                      = ibm_is_vpc.vpc.id
  zone                     = "us-south-1"
  total_ipv4_address_count = 64
}

resource "ibm_is_virtual_endpoint_gateway" "test" {
  name = "mcle-egw"
  vpc  = ibm_is_vpc.vpc.id
  target {
    crn           = "crn:v1:bluemix:public:cloudantnosqldb:us-south:::"
    resource_type = "provider_cloud_service"
  }
  ips {
    subnet = ibm_is_subnet.subnet.id
    name   = "mcle-egw-ip"
  }
}
