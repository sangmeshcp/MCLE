# verifies(L1): aws/iot: UpdateIndexingConfiguration, GetIndexingConfiguration
resource "aws_iot_indexing_configuration" "test" {
  thing_group_indexing_configuration {
    thing_group_indexing_mode = "ON"
  }

  thing_indexing_configuration {
    thing_indexing_mode              = "REGISTRY"
    thing_connectivity_indexing_mode = "OFF"
  }
}
