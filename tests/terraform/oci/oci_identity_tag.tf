# verifies(L1): oci/identity: CreateTag, CreateTagNamespace, DeleteTag, DeleteTagNamespace, GetTag, GetTagNamespace, GetTaggingWorkRequest, GetTenancy, ListAvailabilityDomains, ListFaultDomains, ListRegionSubscriptions, ListRegions, UpdateTag, UpdateTagNamespace

resource "oci_identity_tag_namespace" "ns" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  name           = "Operations"
  description    = "Operations tags"
}

resource "oci_identity_tag" "test" {
  tag_namespace_id = oci_identity_tag_namespace.ns.id
  name             = "CostCenter"
  description      = "Cost center"
  is_cost_tracking = true
}

data "oci_identity_availability_domains" "ads" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
}

data "oci_identity_fault_domains" "fds" {
  compartment_id      = "ocid1.tenancy.oc1..mcle"
  availability_domain = data.oci_identity_availability_domains.ads.availability_domains[0].name
}

data "oci_identity_region_subscriptions" "subs" {
  tenancy_id = "ocid1.tenancy.oc1..mcle"
}

data "oci_identity_tenancy" "t" {
  tenancy_id = "ocid1.tenancy.oc1..mcle"
}

data "oci_identity_regions" "all" {}

output "home" {
  value = [for s in data.oci_identity_region_subscriptions.subs.region_subscriptions : s.region_name if s.is_home_region][0]
}
