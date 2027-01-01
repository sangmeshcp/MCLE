terraform {
  required_providers {
    oci = { source = "oracle/oci" }
  }
}

resource "oci_ons_notification_topic" "events" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  name           = "orders-events"
  description    = "Order events, v1"
}

# The DNS label of a VCN cannot be changed.
resource "oci_core_vcn" "app" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  cidr_blocks    = ["10.0.0.0/16"]
  display_name   = "orders"
  dns_label      = "orders"
}

resource "oci_ons_notification_topic" "audit" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  name           = "orders-audit"
}

resource "oci_ons_notification_topic" "legacy" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  name           = "orders-legacy"
}
