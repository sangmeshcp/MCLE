# verifies(L1): gcp/vpcaccess: projects.locations.connectors.create, projects.locations.connectors.delete, projects.locations.connectors.get

resource "google_vpc_access_connector" "test" {
  name          = "mcle-conn"
  region        = "us-central1"
  ip_cidr_range = "10.8.0.0/28"
  network       = "default"
}
