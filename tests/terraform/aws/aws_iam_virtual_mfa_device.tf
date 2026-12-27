# verifies(L1): aws/iam: CreateVirtualMFADevice, ListVirtualMFADevices, DeleteVirtualMFADevice

resource "aws_iam_virtual_mfa_device" "this" {
  virtual_mfa_device_name = "mcle-tf-mfa"
  tags                    = { team = "a" }
}
