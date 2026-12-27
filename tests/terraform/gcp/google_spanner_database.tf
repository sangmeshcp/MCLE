# verifies(L1): gcp/spanner: projects.instances.create, projects.instances.databases.create, projects.instances.databases.get, projects.instances.databases.dropDatabase

resource "google_spanner_instance" "i" {
  name         = "mcle-spanner"
  config       = "regional-us-central1"
  display_name = "MCLE spanner"
  num_nodes    = 1
}

resource "google_spanner_database" "test" {
  instance            = google_spanner_instance.i.name
  name                = "mcle-db"
  deletion_protection = false

  ddl = [
    "CREATE TABLE singers (id INT64 NOT NULL) PRIMARY KEY (id)",
  ]
}
