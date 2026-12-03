# verifies(L1): gcp/cloudresourcemanager: projects.get
# verifies(L1): gcp/compute: globalAddresses.delete, globalAddresses.get, globalAddresses.insert, networks.delete, networks.get, networks.insert
# verifies(L1): gcp/servicenetworking: services.connections.create, services.connections.deleteConnection, services.connections.list

resource "google_compute_network" "vpc" {
  name                    = "mcle-vpc"
  auto_create_subnetworks = false
}

resource "google_compute_global_address" "range" {
  name          = "mcle-peering"
  purpose       = "VPC_PEERING"
  address_type  = "INTERNAL"
  prefix_length = 16
  network       = google_compute_network.vpc.id
}

resource "google_service_networking_connection" "test" {
  network                 = google_compute_network.vpc.id
  service                 = "servicenetworking.googleapis.com"
  reserved_peering_ranges = [google_compute_global_address.range.name]
}
