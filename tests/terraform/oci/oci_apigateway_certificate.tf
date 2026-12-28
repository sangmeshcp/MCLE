# verifies(L1): oci/apigateway: CreateCertificate, DeleteCertificate, GetCertificate

resource "oci_apigateway_certificate" "test" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  display_name   = "mcle-cert"
  certificate    = "-----BEGIN CERTIFICATE-----\nMIIB\n-----END CERTIFICATE-----"
  private_key    = "-----BEGIN PRIVATE KEY-----\nMIIB\n-----END PRIVATE KEY-----"
}
