# verifies(L1): ibm/codeengine: create_app, create_project, delete_app, delete_project, get_app, get_project
# verifies(L1): ibm/iamidentity: get_token

resource "ibm_code_engine_project" "project" {
  name = "mcle-project"
}

resource "ibm_code_engine_app" "test" {
  project_id      = ibm_code_engine_project.project.project_id
  name            = "mcle-app"
  image_reference = "icr.io/codeengine/helloworld"
  run_env_variables {
    type  = "literal"
    name  = "GREETING"
    value = "hello"
  }
}
