# example: terraform-oci-drg/examples/rpc
# skip: the example passes providers oci.requestor and oci.acceptor without defining them
api_fingerprint      = "00:11:22:33:44:55:66:77:88:99:aa:bb:cc:dd:ee:ff"
api_private_key_path = "{key_path}"
tenancy_id           = "ocid1.tenancy.oc1..mcle"
user_id              = "ocid1.user.oc1..mcle"
compartment_id       = "ocid1.tenancy.oc1..mcle"
label_prefix         = "tf-rpc"
freeform_tags = {
  environment = "dev"
  lab         = "rpc"
}
defined_tags        = {}
region_acceptor     = "us-phoenix-1"
vcn_cidrs_acceptor  = ["10.0.0.0/24"]
region_requestor    = "us-ashburn-1"
vcn_cidrs_requestor = ["192.168.0.0/24"]
