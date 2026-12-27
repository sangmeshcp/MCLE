# verifies(L1): ibm/clouddatabases: get_allowlist, get_autoscaling_conditions, get_configuration_schema, get_default_scaling_groups, get_deployment_info, get_deployment_v4, get_task, list_deployment_scaling_groups, update_user
# verifies(L1): ibm/globalcatalog: get_catalog_entry, get_child_objects, list_catalog_entries
# verifies(L1): ibm/globaltagging: search
# verifies(L1): ibm/iamidentity: get_token
# verifies(L1): ibm/resourcecontroller: create_resource_instance, delete_resource_instance, get_resource_instance
# verifies(L1): ibm/resourcemanager: list_resource_groups

resource "ibm_database" "test" {
  name              = "mcle-postgres"
  service           = "databases-for-postgresql"
  plan              = "standard"
  location          = "us-south"
  adminpassword     = "McleAdminPassword01"
  service_endpoints = "public"
}
