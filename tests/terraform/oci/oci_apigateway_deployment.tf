# verifies(L1): oci/apigateway: CreateDeployment, CreateGateway, DeleteDeployment, DeleteGateway, GetDeployment, GetGateway, GetWorkRequest
# verifies(L1): oci/core: CreateSubnet, CreateVcn, DeleteSubnet, DeleteVcn, GetSubnet, GetVcn

resource "oci_core_vcn" "net" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  cidr_blocks    = ["10.0.0.0/16"]
}

resource "oci_core_subnet" "net" {
  compartment_id = oci_core_vcn.net.compartment_id
  vcn_id         = oci_core_vcn.net.id
  cidr_block     = "10.0.1.0/24"
}

resource "oci_apigateway_gateway" "gw" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  endpoint_type  = "PUBLIC"
  subnet_id      = oci_core_subnet.net.id
  display_name   = "mcle-gw"
}

resource "oci_apigateway_deployment" "test" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  gateway_id     = oci_apigateway_gateway.gw.id
  path_prefix    = "/v1"
  display_name   = "mcle-api"

  specification {
    routes {
      path    = "/hello"
      methods = ["GET"]

      backend {
        type    = "STOCK_RESPONSE_BACKEND"
        status  = 200
        body    = "hello"
      }
    }
  }
}
