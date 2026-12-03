# verifies(L1): gcp/dns: managedZones.create, managedZones.delete, managedZones.get

resource "google_dns_managed_zone" "test" {
  name        = "mcle-zone"
  dns_name    = "mcle.example.com."
  description = "MCLE zone"
  labels = {
    env = "dev"
  }
}
