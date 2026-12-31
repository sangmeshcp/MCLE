# verifies(L2): oci/certificates: CreateCertificateAuthority, GetCertificateAuthority, ScheduleCertificateAuthorityDeletion
# verifies(L2): oci/certificates: CreateCertificate, GetCertificate, ScheduleCertificateDeletion
# verifies(L2): oci/certificates: CreateCaBundle, GetCaBundle, DeleteCaBundle
resource "oci_certificates_management_certificate_authority" "test" {
  compartment_id = "ocid1.compartment.oc1..mcle"
  name           = "mcle-ca"
  kms_key_id     = "ocid1.key.oc1..mcle"
  certificate_authority_config {
    config_type = "ROOT_CA_GENERATED_INTERNALLY"
    subject {
      common_name = "mcle root"
    }
  }
}

resource "oci_certificates_management_certificate" "test" {
  compartment_id = "ocid1.compartment.oc1..mcle"
  name           = "mcle-cert"
  certificate_config {
    config_type                     = "ISSUED_BY_INTERNAL_CA"
    issuer_certificate_authority_id = oci_certificates_management_certificate_authority.test.id
    certificate_profile_type        = "TLS_SERVER"
    subject {
      common_name = "app.example.com"
    }
    subject_alternative_names {
      type  = "DNS"
      value = "app.example.com"
    }
  }
}

resource "oci_certificates_management_ca_bundle" "test" {
  compartment_id = "ocid1.compartment.oc1..mcle"
  name           = "mcle-bundle"
  ca_bundle_pem  = <<-PEM
    -----BEGIN CERTIFICATE-----
    MIIBfTCCASOgAwIBAgIUBUlLAa2ciM7W33+Ntadl9oY2uP4wCgYIKoZIzj0EAwIw
    FDESMBAGA1UEAwwJbWNsZSB0ZXN0MB4XDTI2MTIyOTEzMTUzMloXDTM2MTIyNjEz
    MTUzMlowFDESMBAGA1UEAwwJbWNsZSB0ZXN0MFkwEwYHKoZIzj0CAQYIKoZIzj0D
    AQcDQgAEDiDIoSATZEqREG7FpnXkH0mF8FyT0UklaxAQofMZj3ICzPTuaESV/3Xd
    0TiBNF+it4TSh1l1lkhvD8ekom4ueKNTMFEwHQYDVR0OBBYEFPmKRwsn29QZ/Pil
    ItRVYOKCRWsQMB8GA1UdIwQYMBaAFPmKRwsn29QZ/PilItRVYOKCRWsQMA8GA1Ud
    EwEB/wQFMAMBAf8wCgYIKoZIzj0EAwIDSAAwRQIgdlAGPF/B7rlGRtDK1+W952eV
    ltKO2+ZWX3Cy6KlPOCECIQDJ84RM9u9K0dY14c0+M+cVJL33qyh/XIDnHvm4N8n8
    Kw==
    -----END CERTIFICATE-----
    PEM
}
