# verifies(L2): oci/redis: CreateRedisCluster, GetRedisCluster, DeleteRedisCluster, GetWorkRequest
resource "oci_redis_redis_cluster" "test" {
  compartment_id     = "ocid1.compartment.oc1..mcle"
  display_name       = "mcle-cache"
  node_count         = 2
  node_memory_in_gbs = 4
  software_version   = "VALKEY_8_1"
  subnet_id          = "ocid1.subnet.oc1..mcle"
  freeform_tags      = { env = "test" }
}
