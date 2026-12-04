# example: terraform-oci-drg/examples/drg
api_fingerprint      = "00:11:22:33:44:55:66:77:88:99:aa:bb:cc:dd:ee:ff"
api_private_key_path = "{key_path}"
region               = "us-ashburn-1"
tenancy_id           = "ocid1.tenancy.oc1..mcle"
user_id              = "ocid1.user.oc1..mcle"
compartment_id       = "ocid1.tenancy.oc1..mcle"
drg_display_name     = "drg_hub"
label_prefix         = "terraform-oci"
vcn_spokes = {
  "vcn_spoke1" : {
    "cidrs" : ["10.0.1.0/24", "10.0.2.0/24"],
    "create_internet_gateway" : true,
    "create_nat_gateway" : true,
    "create_service_gateway" : true,
    "dns_label" : "spoke1",
    "enable_ipv6" : true,
    "lockdown_default_seclist" : true
  },
  "vcn_spoke2" : {
    "cidrs" : ["10.0.3.0/24"],
    "create_internet_gateway" : true,
    "create_nat_gateway" : false,
    "create_service_gateway" : true,
    "dns_label" : "spoke2",
    "enable_ipv6" : false,
    "lockdown_default_seclist" : true
  }
}
