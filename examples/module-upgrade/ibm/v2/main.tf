terraform {
  required_providers {
    ibm = { source = "IBM-Cloud/ibm" }
  }
}

resource "ibm_iam_access_group" "app" {
  name        = "orders-operators"
  description = "Order operators, v2"
}

# The public key of an SSH key cannot be changed.
resource "ibm_is_ssh_key" "deploy" {
  name       = "orders-deploy"
  public_key = "ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAABAQCzXs8cwbE9PdcHNSrQsmRPYFSZldPf+mpzYEySuPT9irRO1Soooko22he9+e79HpXf5wvbQcET7MJaSzZSU8ijrhkiUpz2lJqaB1f6mfor91i7ldpy7ja4+U8A5hEZO5XTDX45papbpV+2OJ3Xq0yKTkHqaPYl3nplDQjKn4Fh/if+s08qpqG4rPRj6iahbAd6OU+oUJGgKqfwYtQ1z2ZWLbH/HEYR0CuMxiQReCITlL5RgMT9T08OXj7GC4uvhiF5eYsEJ/A1zwDEJyQWWtTgzXajYlHXIM2LI+gB2EhYemDnBag4Qc7mBySFHeDCiqoJdz2FHt9R1jtdaICOwBNv example"
}

resource "ibm_is_vpc" "app" {
  name = "orders"
}

resource "ibm_iam_service_id" "worker" {
  name = "orders-worker"
}
