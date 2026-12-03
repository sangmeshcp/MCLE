# verifies(L1): oci/core: CreateVolume, DeleteVolume, GetVolume, GetVolumeBackupPolicyAssetAssignment
# verifies(L1): oci/identity: ListAvailabilityDomains

resource "oci_core_volume" "test" {
  compartment_id      = "ocid1.tenancy.oc1..mcle"
  availability_domain = data.oci_identity_availability_domains.ads.availability_domains[0].name
  display_name        = "mcle-volume"
  size_in_gbs         = 100
  vpus_per_gb         = 20
}

data "oci_identity_availability_domains" "ads" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
}
