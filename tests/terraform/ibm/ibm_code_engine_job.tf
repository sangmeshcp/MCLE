# verifies(L1): ibm/codeengine: create_job, create_project, delete_job, delete_project, get_job, get_project
# verifies(L1): ibm/iamidentity: get_token

resource "ibm_code_engine_project" "project" {
  name = "mcle-project"
}

resource "ibm_code_engine_job" "test" {
  project_id       = ibm_code_engine_project.project.project_id
  name             = "mcle-job"
  image_reference  = "icr.io/codeengine/helloworld"
  scale_array_spec = "0-2"
}
