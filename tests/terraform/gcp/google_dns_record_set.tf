# verifies(L1): gcp/dns: changes.create, changes.get, managedZones.create, managedZones.delete, managedZones.get, resourceRecordSets.list

resource "google_dns_managed_zone" "z" {
  name     = "mcle-zone"
  dns_name = "mcle.example.com."
}

resource "google_dns_record_set" "test" {
  name         = "www.${google_dns_managed_zone.z.dns_name}"
  managed_zone = google_dns_managed_zone.z.name
  type         = "A"
  ttl          = 300
  rrdatas      = ["10.0.0.1", "10.0.0.2"]
}
