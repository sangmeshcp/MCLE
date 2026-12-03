# verifies(L1): gcp/sql: sql.instances.delete, sql.instances.get, sql.instances.insert, sql.users.delete, sql.users.insert, sql.users.list

resource "google_sql_database_instance" "db" {
  name                = "mcle-db"
  database_version    = "POSTGRES_15"
  region              = "us-central1"
  deletion_protection = false

  settings {
    tier = "db-f1-micro"
  }
}

resource "google_sql_user" "test" {
  name     = "app"
  instance = google_sql_database_instance.db.name
  password = "not-a-real-password"
}
