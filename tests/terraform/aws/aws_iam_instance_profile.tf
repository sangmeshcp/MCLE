# verifies(L1): aws/iam: AddRoleToInstanceProfile, CreateInstanceProfile, CreateRole, DeleteInstanceProfile, DeleteRole, GetInstanceProfile, GetRole, ListAttachedRolePolicies, ListInstanceProfilesForRole, ListRolePolicies, RemoveRoleFromInstanceProfile

resource "aws_iam_role" "r" {
  name = "mcle-tf-ip-role"
  assume_role_policy = jsonencode({
    Version   = "2012-10-17"
    Statement = [{ Effect = "Allow", Action = "sts:AssumeRole", Principal = { Service = "ec2.amazonaws.com" } }]
  })
}

resource "aws_iam_instance_profile" "this" {
  name = "mcle-tf-profile"
  role = aws_iam_role.r.name
}
