# verifies(L2): aws/iot: CreateKeysAndCertificate, DescribeCertificate, UpdateCertificate, DeleteCertificate, CreatePolicy, GetPolicy, AttachPolicy, DetachPolicy, DeletePolicy, AttachThingPrincipal, DetachThingPrincipal

resource "aws_iot_certificate" "this" {
  active = true
}

resource "aws_iot_policy" "this" {
  name = "mcle-tf-policy"
  policy = jsonencode({
    Version   = "2012-10-17"
    Statement = [{ Effect = "Allow", Action = "iot:Connect", Resource = "*" }]
  })
}

resource "aws_iot_policy_attachment" "this" {
  policy = aws_iot_policy.this.name
  target = aws_iot_certificate.this.arn
}

resource "aws_iot_thing" "device" {
  name = "mcle-tf-device"
}

resource "aws_iot_thing_principal_attachment" "this" {
  thing     = aws_iot_thing.device.name
  principal = aws_iot_certificate.this.arn
}
