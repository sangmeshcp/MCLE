terraform {
  required_providers {
    oci = { source = "oracle/oci" }
  }
}

resource "oci_ons_notification_topic" "events" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  name           = "orders-events"
  description    = "Order events, v2"
}

# The DNS label of a VCN cannot be changed.
resource "oci_core_vcn" "app" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  cidr_blocks    = ["10.0.0.0/16"]
  display_name   = "orders"
  dns_label      = "ordersv2"
}

resource "oci_ons_notification_topic" "audit" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  name           = "orders-audit"
}

resource "oci_ons_notification_topic" "failed" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  name           = "orders-failed"
}
