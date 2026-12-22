# verifies(L1): aws/sesv2: CreateConfigurationSet, DeleteConfigurationSet, GetConfigurationSet

resource "aws_sesv2_configuration_set" "this" {
  configuration_set_name = "mcle-tf-set"
}
