# verifies(L1): aws/ecs: PutAccountSettingDefault, ListAccountSettings

resource "aws_ecs_account_setting_default" "this" {
  name  = "containerInsights"
  value = "enabled"
}
