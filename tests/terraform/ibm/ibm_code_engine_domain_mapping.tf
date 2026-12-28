# verifies(L1): ibm/codeengine: create_domain_mapping, get_domain_mapping, delete_domain_mapping
# verifies(L1): ibm/codeengine: create_build, get_build, delete_build

resource "ibm_code_engine_project" "test" {
  name = "mcle-domains"
}

resource "ibm_code_engine_app" "test" {
  project_id      = ibm_code_engine_project.test.project_id
  name            = "mcle-app"
  image_reference = "icr.io/codeengine/helloworld"
}

resource "ibm_code_engine_secret" "tls" {
  project_id = ibm_code_engine_project.test.project_id
  name       = "mcle-tls"
  format     = "tls"
  data = {
    tls_cert = "cert"
    tls_key  = "key"
  }
}

resource "ibm_code_engine_secret" "registry" {
  project_id = ibm_code_engine_project.test.project_id
  name       = "mcle-registry"
  format     = "registry"
  data = {
    username = "iamapikey"
    password = "secret"
    server   = "icr.io"
  }
}

resource "ibm_code_engine_domain_mapping" "test" {
  project_id = ibm_code_engine_project.test.project_id
  name       = "www.example.com"
  tls_secret = ibm_code_engine_secret.tls.name
  component {
    name          = ibm_code_engine_app.test.name
    resource_type = "app_v2"
  }
}

resource "ibm_code_engine_build" "test" {
  project_id    = ibm_code_engine_project.test.project_id
  name          = "mcle-build"
  output_image  = "icr.io/mcle/app"
  output_secret = ibm_code_engine_secret.registry.name
  source_url    = "https://github.com/IBM/CodeEngine"
  strategy_type = "dockerfile"
}
