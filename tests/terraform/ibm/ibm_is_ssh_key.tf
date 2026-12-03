# verifies(L1): ibm/globaltagging: list_tags, search
# verifies(L1): ibm/iamidentity: get_token
# verifies(L1): ibm/vpc: create_key, delete_key, get_key

resource "ibm_is_ssh_key" "test" {
  name       = "mcle-key"
  public_key = "ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAABAQDH4M6tbqgmVQnfgLcJwJfbhGqh3iOJ2zl2vBKTmqKwtGr7lBEjDdvgFPHHuY3+3xQtKfVmP27jM+hAYWJPHCC2dT2klNAgaGVbYNMGt2lQ5lROnMsl3NQ/q4IdZSJM6+KnlDGqfKlfI4P1D8KRXaFz5mdrMfXuslPTVi5L0oOhOq8Ql1DRLbrT6dL6tJAs6WP2fBCm1UbUaGVvaHSwhiYn1T9u0CP3sTkFnFMKpcO0XkJ/fXg/GkUj20VvBcexudyPb9zz0JD4ELI+Xe5IYfNGYLHzXUQ2BkGJ1FJWcsvGzHXDWcaztPn2OpJMcZbQEMqi9Wld6/Om7ylRm0GABnVP mcle"
}
