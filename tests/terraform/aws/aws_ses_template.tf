# verifies(L1): aws/ses: CreateTemplate, DeleteTemplate, GetTemplate

resource "aws_ses_template" "this" {
  name    = "mcle-tf-template"
  subject = "Hello {{name}}"
  text    = "Hello {{name}}"
}
