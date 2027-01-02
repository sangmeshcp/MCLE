# verifies(L1): gcp/servicedirectory: projects.locations.namespaces.create, projects.locations.namespaces.services.create, projects.locations.namespaces.services.endpoints.create

resource "google_service_directory_namespace" "ns" {
  namespace_id = "mcle-ns"
  location     = "us-central1"
  labels       = { env = "test" }
}

resource "google_service_directory_service" "svc" {
  service_id = "mcle-svc"
  namespace  = google_service_directory_namespace.ns.id
  metadata   = { owner = "team" }
}

resource "google_service_directory_endpoint" "ep" {
  endpoint_id = "mcle-ep"
  service     = google_service_directory_service.svc.id
  address     = "10.0.0.4"
  port        = 8443
  metadata    = { zone = "a" }
}
