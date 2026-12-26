# verifies(L1): gcp/bigtable: projects.instances.create, projects.instances.appProfiles.create, projects.instances.appProfiles.get, projects.instances.appProfiles.delete, projects.instances.tables.create

resource "google_bigtable_instance" "i" {
  name                = "mcle-bigtable"
  deletion_protection = false

  cluster {
    cluster_id = "mcle-bigtable-c1"
    zone       = "us-central1-a"
    num_nodes  = 1
  }
}

resource "google_bigtable_app_profile" "test" {
  instance        = google_bigtable_instance.i.name
  app_profile_id  = "batch"
  ignore_warnings = true

  single_cluster_routing {
    cluster_id = "mcle-bigtable-c1"
  }
}

resource "google_bigtable_table" "t" {
  name          = "events"
  instance_name = google_bigtable_instance.i.name

  column_family {
    family = "cf"
  }
}
