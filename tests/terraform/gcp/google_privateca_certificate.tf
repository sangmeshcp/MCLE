# verifies(L1): gcp/privateca: projects.locations.caPools.create, projects.locations.caPools.get, projects.locations.caPools.delete
# verifies(L1): gcp/privateca: projects.locations.caPools.certificateAuthorities.create, projects.locations.caPools.certificateAuthorities.enable, projects.locations.caPools.certificateAuthorities.activate, projects.locations.caPools.certificateAuthorities.delete
# verifies(L1): gcp/privateca: projects.locations.caPools.certificates.create, projects.locations.caPools.certificates.revoke, projects.locations.certificateTemplates.create

resource "google_privateca_ca_pool" "pool" {
  name     = "mcle-pool"
  location = "us-central1"
  tier     = "ENTERPRISE"
  labels   = { env = "test" }
  publishing_options {
    publish_ca_cert = true
    publish_crl     = true
  }
}

resource "google_privateca_certificate_authority" "root" {
  pool                                   = google_privateca_ca_pool.pool.name
  location                               = "us-central1"
  certificate_authority_id               = "mcle-root"
  deletion_protection                    = false
  ignore_active_certificates_on_deletion = true
  skip_grace_period                      = true
  config {
    subject_config {
      subject {
        organization = "MCLE"
        common_name  = "mcle-root"
      }
    }
    x509_config {
      ca_options {
        is_ca = true
      }
      key_usage {
        base_key_usage {
          cert_sign = true
          crl_sign  = true
        }
        extended_key_usage {}
      }
    }
  }
  key_spec {
    algorithm = "EC_P256_SHA256"
  }
}

resource "google_privateca_certificate_authority" "sub" {
  pool                                   = google_privateca_ca_pool.pool.name
  location                               = "us-central1"
  certificate_authority_id               = "mcle-sub"
  type                                   = "SUBORDINATE"
  deletion_protection                    = false
  ignore_active_certificates_on_deletion = true
  skip_grace_period                      = true
  subordinate_config {
    certificate_authority = google_privateca_certificate_authority.root.name
  }
  config {
    subject_config {
      subject {
        organization = "MCLE"
        common_name  = "mcle-sub"
      }
    }
    x509_config {
      ca_options {
        is_ca                  = true
        max_issuer_path_length = 0
      }
      key_usage {
        base_key_usage {
          cert_sign = true
          crl_sign  = true
        }
        extended_key_usage {}
      }
    }
  }
  key_spec {
    algorithm = "EC_P256_SHA256"
  }
}

resource "google_privateca_certificate_template" "server" {
  name     = "mcle-server"
  location = "us-central1"
  predefined_values {
    ca_options {
      is_ca = false
    }
    key_usage {
      base_key_usage {
        digital_signature = true
      }
      extended_key_usage {
        server_auth = true
      }
    }
  }
}

resource "google_privateca_certificate" "leaf" {
  name                  = "mcle-leaf"
  pool                  = google_privateca_ca_pool.pool.name
  location              = "us-central1"
  certificate_authority = google_privateca_certificate_authority.root.certificate_authority_id
  certificate_template  = google_privateca_certificate_template.server.id
  lifetime              = "86400s"
  config {
    subject_config {
      subject {
        common_name  = "web.example.com"
        organization = "MCLE"
      }
      subject_alt_name {
        dns_names = ["web.example.com"]
      }
    }
    x509_config {
      ca_options {
        is_ca = false
      }
      key_usage {
        base_key_usage {}
        extended_key_usage {}
      }
    }
    public_key {
      format = "PEM"
      key    = "LS0tLS1CRUdJTiBQVUJMSUMgS0VZLS0tLS0KTUZrd0V3WUhLb1pJemowQ0FRWUlLb1pJemowREFRY0RRZ0FFZWNuUmhXcFBxYlY0eDZYU3FZQmZvVE9JTk9ORgo5WkVNZXdOczROVGNHMnl3ZklTMkhOY2NXcFVBa2JuODdieERwbGIvVkMxRE51RkRieWtuSU9Ca3pRPT0KLS0tLS1FTkQgUFVCTElDIEtFWS0tLS0tCg=="
    }
  }
}
