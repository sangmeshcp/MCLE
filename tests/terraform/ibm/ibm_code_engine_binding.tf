# verifies(L1): ibm/codeengine: create_secret, create_binding, get_binding, delete_binding

resource "ibm_resource_instance" "cos" {
  name     = "mcle-ce-cos"
  service  = "cloud-object-storage"
  plan     = "standard"
  location = "global"
}

resource "ibm_resource_key" "key" {
  name                 = "mcle-ce-key"
  role                 = "Writer"
  resource_instance_id = ibm_resource_instance.cos.id
}

resource "ibm_code_engine_project" "test" {
  name = "mcle-bindings"
}

resource "ibm_code_engine_job" "test" {
  project_id      = ibm_code_engine_project.test.project_id
  name            = "mcle-job"
  image_reference = "icr.io/codeengine/helloworld"
}

resource "ibm_code_engine_secret" "access" {
  project_id = ibm_code_engine_project.test.project_id
  name       = "mcle-access"
  format     = "service_access"
  service_access {
    resource_key {
      id = ibm_resource_key.key.id
    }
    service_instance {
      id = ibm_resource_instance.cos.guid
    }
  }
}

resource "ibm_code_engine_binding" "test" {
  project_id = ibm_code_engine_project.test.project_id
  component {
    name          = ibm_code_engine_job.test.name
    resource_type = "job_v2"
  }
  prefix      = "COS"
  secret_name = ibm_code_engine_secret.access.name
}
