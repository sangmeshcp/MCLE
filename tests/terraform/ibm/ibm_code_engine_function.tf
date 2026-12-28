# verifies(L1): ibm/codeengine: create_function, create_project, delete_function, delete_project, get_function, get_project
# verifies(L1): ibm/iamidentity: get_token

resource "ibm_code_engine_project" "project" {
  name = "mcle-project"
}

resource "ibm_code_engine_function" "test" {
  project_id     = ibm_code_engine_project.project.project_id
  name           = "mcle-function"
  runtime        = "nodejs-20"
  code_reference = "data:text/plain;base64,ZnVuY3Rpb24gbWFpbigpIHsgcmV0dXJuIHt9OyB9"
}
