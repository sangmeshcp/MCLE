# verifies(L1): aws/sns: SetSMSAttributes, GetSMSAttributes
resource "aws_sns_sms_preferences" "p" {
  default_sender_id = "Shop"
  default_sms_type  = "Transactional"
}
