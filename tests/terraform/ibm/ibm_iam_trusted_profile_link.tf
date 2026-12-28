# verifies(L1): ibm/iamidentity: create_link, get_link, delete_link

resource "ibm_iam_trusted_profile" "test" {
  name = "mcle-linked"
}

resource "ibm_iam_trusted_profile_link" "test" {
  profile_id = ibm_iam_trusted_profile.test.id
  cr_type    = "IKS_SA"
  name       = "sa"
  link {
    crn       = "crn:v1:bluemix:public:containers-kubernetes:us-south:a/6d636c65000000000000000000000000:c1::"
    namespace = "default"
    name      = "sa"
  }
}
