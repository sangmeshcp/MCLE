# example: terraform-oci-vcn/examples/custom_route_rules
api_fingerprint      = "00:11:22:33:44:55:66:77:88:99:aa:bb:cc:dd:ee:ff"
api_private_key_path = "unused"
region               = "us-ashburn-1"
tenancy_id           = "ocid1.tenancy.oc1..mcle"
user_id              = "ocid1.user.oc1..mcle"
compartment_id       = "ocid1.tenancy.oc1..mcle"
label_prefix         = "dev"

create_internet_gateway  = true
create_nat_gateway       = true
create_service_gateway   = true
enable_ipv6              = false
lockdown_default_seclist = true

vcn_cidrs     = ["10.0.0.0/16"]
vcn_dns_label = "vcn"
vcn_name      = "vcn"

freeform_tags = {
  environment = "dev"
  lob         = "finance"
}
defined_tags = {}

internet_gateway_display_name = "igw"
nat_gateway_display_name      = "ngw"
service_gateway_display_name  = "sgw"
attached_drg_id               = null

internet_gateway_route_rules = [
  {
    destination       = "203.0.113.0/24"
    destination_type  = "CIDR_BLOCK"
    network_entity_id = "internet_gateway"
    description       = "To the internet gateway created by this module"
  },
]
