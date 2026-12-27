# verifies(L1): aws/iam: UploadSSHPublicKey, GetSSHPublicKey, DeleteSSHPublicKey

resource "aws_iam_user" "u" {
  name = "mcle-tf-sshuser"
}

resource "aws_iam_user_ssh_key" "this" {
  username   = aws_iam_user.u.name
  encoding   = "SSH"
  public_key = "ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAABAQCFL9RKg0j2pt1lDcRXJLjr/ENZqmK/0NczdChsAKSyrlOjCcyGodZy3dw38M4n47xUnbK7nm/3qjU8wEHlHDbsdPMDuAR9MKJdRElsogEhfMVLvUqaDERd53/tZ26l3Gwh62apfkHcfj3LB+MDDIyR76wGW2ZjiN9IMo87DdVd5g4c8nUE8F3fI6zid2HJ3QIY7EuwAndMvEflbYixRQj3bkFJSOWGHcppYbgzjlWUYoGO2YmWO12ZYXxP0zrS/HesjbI1ZfSD0CeCJV1t+a2PtBz2uRmSZrsOvEckx7U8B0TWXNhBiYjhfhqwC8Y5qHZ6bJ+v/gSVaJVaN3ADX8XT"
}
