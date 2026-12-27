# verifies(L1): aws/iam: UploadServerCertificate, GetServerCertificate, DeleteServerCertificate
# The certificate is self signed and its key was thrown away; the private key is a placeholder.

resource "aws_iam_server_certificate" "this" {
  name             = "mcle-tf-cert"
  certificate_body = <<-EOT
    -----BEGIN CERTIFICATE-----
    MIIDCTCCAfGgAwIBAgIUKuUyVuUU4WX61ao9nCTznivTgLQwDQYJKoZIhvcNAQEL
    BQAwFDESMBAGA1UEAwwJbWNsZS50ZXN0MB4XDTI2MTIyNzA4MzkxMloXDTMxMDIw
    NDA4MzkxMlowFDESMBAGA1UEAwwJbWNsZS50ZXN0MIIBIjANBgkqhkiG9w0BAQEF
    AAOCAQ8AMIIBCgKCAQEAhS/USoNI9qbdZQ3EVyS46/xDWapiv9DXM3QobACksq5T
    ownMhqHWct3cN/DOJ+O8VJ2yu55v96o1PMBB5Rw27HTzA7gEfTCiXURJbKIBIXzF
    S71KmgxEXed/7WdupdxsIetmqX5B3H49ywfjAwyMke+sBltmY4jfSDKPOw3VXeYO
    HPJ1BPBd3yOs4ndhyd0CGOxLsAJ3TLxH5W2IsUUI925BSUjlhh3KaWG4M45VlGKB
    jtmJljtdmWF8T9M60vx3rI2yNWX0g9AngiVdbfmtj7Qc9rkZkma7DrxHJMe1PAdE
    1lzYQYmI4X4asAvGOah2emyfr/4ElWiVWjdwA1/F0wIDAQABo1MwUTAdBgNVHQ4E
    FgQU0ugoW0249dW65EdskpBkIlJDrkkwHwYDVR0jBBgwFoAU0ugoW0249dW65Eds
    kpBkIlJDrkkwDwYDVR0TAQH/BAUwAwEB/zANBgkqhkiG9w0BAQsFAAOCAQEACwfw
    fdVkRN5SlMy7jCdsGlHbJ1ZwvQIp39VQPjMddmdZAmh1Bz+bzZJ3eewos4ReG4Bt
    LkJ7Q1NDfhXEQ+Uxv/ggx2IhB2AFW6Zg2LNCoZOQ5Xx1eP4qjTopvBJ4qKm+V31U
    hO0SfUCsb54IiS0DuysCVu8ELNBBUV8W1BIIUFjiwn8ntdYQNpk6L7F9kXsePn5J
    s+jlR3+BZu9vapHfh/p0L/+PX9+PdTqiciCSdhXR2SnHOK+fSxSpa/dg2s9ElvRx
    lz2TwN9eO9m0H+tjDntM6QIvfW4rzyz+cBElwAROX6GzxpoDoWDNg0aEV8HxCjbV
    P1p7i1A+/2tfgdEEwA==
    -----END CERTIFICATE-----
  EOT
  private_key      = <<-EOT
    -----BEGIN PRIVATE KEY-----
    bm90IGEgcmVhbCBrZXk6IE1DTEUgY2hlY2tzIG9ubHkgdGhlIGZvcm0=
    -----END PRIVATE KEY-----
  EOT
}
