# verifies(L2): gcp/certificatemanager: projects.locations.certificates.create, projects.locations.certificates.get, projects.locations.certificates.delete
# verifies(L2): gcp/certificatemanager: projects.locations.certificateMaps.create, projects.locations.certificateMaps.certificateMapEntries.create, projects.locations.dnsAuthorizations.create

resource "google_certificate_manager_dns_authorization" "auth" {
  name   = "mcle-auth"
  domain = "tf.example.com"
}

resource "google_certificate_manager_certificate" "managed" {
  name        = "mcle-managed"
  description = "created by terraform"
  managed {
    domains            = [google_certificate_manager_dns_authorization.auth.domain]
    dns_authorizations = [google_certificate_manager_dns_authorization.auth.id]
  }
}

resource "google_certificate_manager_certificate_map" "map" {
  name   = "mcle-map"
  labels = { env = "test" }
}

resource "google_certificate_manager_certificate_map_entry" "entry" {
  name         = "mcle-entry"
  map          = google_certificate_manager_certificate_map.map.name
  certificates = [google_certificate_manager_certificate.managed.id]
  hostname     = "tf.example.com"
}

resource "google_certificate_manager_trust_config" "trust" {
  name     = "mcle-trust"
  location = "global"
}
