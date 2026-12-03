# verifies(L1): ibm/codeengine: create_project, delete_project, get_project
# verifies(L1): ibm/iamidentity: get_token

resource "ibm_code_engine_project" "test" {
  name = "mcle-project"
}
