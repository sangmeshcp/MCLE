# verifies(L1): aws/iam: CreateSAMLProvider, DeleteSAMLProvider, GetSAMLProvider

resource "aws_iam_saml_provider" "this" {
  name                   = "mcle-tf-saml"
  saml_metadata_document = "<?xml version=\"1.0\"?><md:EntityDescriptor xmlns:md=\"urn:oasis:names:tc:SAML:2.0:metadata\" entityID=\"https://idp.example.com\">${join("", [for i in range(100) : "<!-- pad -->"])}</md:EntityDescriptor>"
  tags                   = { team = "a" }
}
