# verifies(L1): aws/appconfig: CreateExtension, GetExtension, DeleteExtension, CreateExtensionAssociation, GetExtensionAssociation, DeleteExtensionAssociation

data "aws_iam_policy_document" "trust" {
  statement {
    actions = ["sts:AssumeRole"]
    principals {
      type        = "Service"
      identifiers = ["appconfig.amazonaws.com"]
    }
  }
}

resource "aws_iam_role" "this" {
  name               = "mcle-tf-appconfig-ext"
  assume_role_policy = data.aws_iam_policy_document.trust.json
}

resource "aws_appconfig_application" "this" {
  name = "mcle-tf-ext"
}

resource "aws_appconfig_extension" "this" {
  name = "mcle-tf"
  action_point {
    point = "ON_DEPLOYMENT_COMPLETE"
    action {
      name     = "done"
      role_arn = aws_iam_role.this.arn
      uri      = "arn:aws:lambda:us-east-1:000000000000:function:mcle-tf"
    }
  }
}

resource "aws_appconfig_extension_association" "this" {
  extension_arn = aws_appconfig_extension.this.arn
  resource_arn  = aws_appconfig_application.this.arn
}
