# verifies(L1): aws/iot: RegisterCACertificate, DescribeCACertificate, UpdateCACertificate, DeleteCACertificate
# A public certificate made for this fixture; its key was discarded.
resource "aws_iot_ca_certificate" "test" {
  active                  = true
  allow_auto_registration = false
  certificate_mode        = "SNI_ONLY"
  ca_certificate_pem      = <<-PEM
    -----BEGIN CERTIFICATE-----
    MIIDITCCAgmgAwIBAgIUWGtgpx0deNHLzsyquglhrf30cI4wDQYJKoZIhvcNAQEL
    BQAwHzEdMBsGA1UEAwwUdGVycmFmb3JtIGZpeHR1cmUgQ0EwIBcNMjcwMTAyMDQy
    NTQ4WhgPMjA1NjEyMjUwNDI1NDhaMB8xHTAbBgNVBAMMFHRlcnJhZm9ybSBmaXh0
    dXJlIENBMIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEA55yBxmImJGsn
    3VMLlfRQhXnUmrStyUqnA6kkgfuPE3glKzlRges0LWR2rw7yOHc54cxWnoDh5cOy
    Cr3nKhd2k/F6EPhSfdmZkLbOzfkwsGaYTmgas8CSK9/Cz9miI0kmyy1TphL4b3i7
    1/YEJGTXbBAQQgaPWURIF4uRE2yEJMkz0MFodMj7rJuTgeh5AnWfj+qvJefDkgjr
    S7gFug9cyIkpgqLhYp1/fco2eza5H9QsM5AVw4V6hjwseNEh4p70GBFaSZFRMnAB
    yShtVVTBsyECLspy/iNrkN4e6RzYrANNTn1iwF0lhNzbCPV4Szjl5S5JOISQkcKt
    a2p/eeBtFQIDAQABo1MwUTAdBgNVHQ4EFgQUvY+NRD24qyNB/naVuCG/a8W3dBkw
    HwYDVR0jBBgwFoAUvY+NRD24qyNB/naVuCG/a8W3dBkwDwYDVR0TAQH/BAUwAwEB
    /zANBgkqhkiG9w0BAQsFAAOCAQEAD/vQVC3BiHTuoz8wTH099xc4YI9ormfBBl5t
    jjDzWFioMkTelWafsaFtEJNd7252kfm5koeZnfhWntLNa1UlXQG/9lDQ5VLDLFPs
    fSjwwX0eBqcRJoJ57K7X46IbTf+KrD2kHZobHwRoQm5P95Dq85Dg/RzD/2X09scB
    93dwiS2UT8kkeUtRHpo/NXtgW56SKoasMB8s6HkogYpsHZPNL+51QG1TH327yZHS
    MrIEsvzysYzyPfzckAK+tKiGE3a9xxURhvrupVbf4+5CuYXN2Dwoo2UA1yXZrQi6
    WQbTSNz+TqOtcBg5k1fIOd/M7GlDHqP0bsLrwQapdRRCfrSPPg==
    -----END CERTIFICATE-----
  PEM
}
