# verifies(L1): gcp/compute: globalAddresses.delete, globalAddresses.get, globalAddresses.insert, networks.delete, networks.get, networks.insert

resource "google_compute_network" "vpc" {
  name                    = "mcle-vpc"
  auto_create_subnetworks = false
}

resource "google_compute_global_address" "test" {
  name          = "mcle-peering"
  purpose       = "VPC_PEERING"
  address_type  = "INTERNAL"
  prefix_length = 16
  network       = google_compute_network.vpc.id
}
