# example: terraform-oci-tdf-iam-users-groups/examples/Simple-IAM-users-to-existing-group
# skip: the example's inputs fail the module's variable types under Terraform 1.x
tenancy_id       = "ocid1.tenancy.oc1..mcle"
user_id          = "ocid1.user.oc1..mcle"
fingerprint      = "00:11:22:33:44:55:66:77:88:99:aa:bb:cc:dd:ee:ff"
private_key_path = "{key_path}"
region           = "us-ashburn-1"
