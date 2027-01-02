# verifies(L1): aws/iot: GetRegistrationCode
data "aws_iot_registration_code" "test" {}

output "code" {
  value = data.aws_iot_registration_code.test.id
}
