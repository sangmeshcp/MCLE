# verifies(L1): aws/ssoadmin: ListInstances, CreatePermissionSet, DescribePermissionSet, DeletePermissionSet, ListTagsForResource, AttachManagedPolicyToPermissionSet, ListManagedPoliciesInPermissionSet, DetachManagedPolicyFromPermissionSet, PutInlinePolicyToPermissionSet, GetInlinePolicyForPermissionSet, DeleteInlinePolicyFromPermissionSet, ProvisionPermissionSet, DescribePermissionSetProvisioningStatus

data "aws_ssoadmin_instances" "this" {}

resource "aws_ssoadmin_permission_set" "this" {
  name             = "mcle-tf-set"
  description      = "read only"
  instance_arn     = tolist(data.aws_ssoadmin_instances.this.arns)[0]
  session_duration = "PT2H"

  tags = { env = "test" }
}

resource "aws_ssoadmin_managed_policy_attachment" "this" {
  instance_arn       = aws_ssoadmin_permission_set.this.instance_arn
  permission_set_arn = aws_ssoadmin_permission_set.this.arn
  managed_policy_arn = "arn:aws:iam::aws:policy/ReadOnlyAccess"
}

resource "aws_ssoadmin_permission_set_inline_policy" "this" {
  instance_arn       = aws_ssoadmin_permission_set.this.instance_arn
  permission_set_arn = aws_ssoadmin_permission_set.this.arn
  inline_policy = jsonencode({
    Version   = "2012-10-17"
    Statement = [{ Effect = "Allow", Action = "s3:ListAllMyBuckets", Resource = "*" }]
  })
}
