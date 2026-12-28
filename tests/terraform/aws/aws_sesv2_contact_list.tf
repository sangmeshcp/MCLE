# verifies(L1): aws/sesv2: CreateContactList, GetContactList, DeleteContactList, CreateDedicatedIpPool, GetDedicatedIpPool, DeleteDedicatedIpPool

resource "aws_sesv2_contact_list" "this" {
  contact_list_name = "mcle-tf"
}

resource "aws_sesv2_dedicated_ip_pool" "this" {
  pool_name = "mcle-tf"
}
